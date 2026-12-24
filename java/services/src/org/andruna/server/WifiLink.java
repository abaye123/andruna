package org.andruna.server;

import android.os.Handler;
import android.os.HandlerThread;
import android.os.Message;
import android.util.Slog;

import java.io.IOException;
import java.security.SecureRandom;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;

/**
 * The PC's Wi-Fi through sysd (ADR 0267), for {@link WifiService} and
 * {@link ConnectivityService}. sysd asks the user before it joins a network
 * and puts the PC back on its own when the join ends; this class carries
 * the requests and hands the events to who asked.
 */
final class WifiLink {
    private static final String TAG = "AndrunaWifi";
    private static final long CALL_TIMEOUT_MS = 20_000;
    /** Android's own scans, for a request with a pattern. */
    static final BrokerCodec.Caller SYSTEM =
            new BrokerCodec.Caller(android.os.Process.SYSTEM_UID, "android");

    /** Told on {@link #handler}'s thread. */
    interface Joiner {
        /** The PC is on the network. */
        void joined();

        /**
         * It ended without {@link #leave}, or was never joined; then
         * {@code reason} is one of {@link WifiWire}'s, else 0.
         */
        void ended(int reason);
    }

    /** Told on {@link #handler}'s thread. */
    interface Listener {
        void scanned(boolean ok);

        /** The adapter connected, disconnected, came, went or was switched. */
        void changed();
    }

    private final Handler mHandler;
    private final Map<Integer, Joiner> mJoins = new HashMap<>();
    private final List<Listener> mListeners = new CopyOnWriteArrayList<>();
    // Not from 1: sysd may still be ending what an earlier system server
    // joined.
    private int mNextId = 1 + new SecureRandom().nextInt(1 << 30);
    private Broker mNoticeSource;

    WifiLink() {
        HandlerThread t = new HandlerThread("andruna-wifi");
        t.start();
        mHandler = new Handler(t.getLooper()) {
            @Override
            public void dispatchMessage(Message m) {
                try {
                    super.dispatchMessage(m);
                } catch (RuntimeException e) {
                    // What an app sent must not end the system server.
                    Slog.e(TAG, "Wi-Fi task failed", e);
                }
            }
        };
    }

    Handler handler() {
        return mHandler;
    }

    void addListener(Listener l) {
        mListeners.add(l);
    }

    private Broker broker() {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b != null) {
            synchronized (this) {
                if (mNoticeSource != b) {
                    mNoticeSource = b;
                    b.addNoticeListener(this::onNotice);
                }
            }
        }
        return b;
    }

    /** One request to sysd; status -EIO when it cannot be asked. */
    private WifiWire.Response ask(BrokerCodec.Caller caller, int op, byte[] request) {
        WifiWire.Response failed = new WifiWire.Response();
        failed.status = -WifiWire.EIO;
        Broker b = broker();
        if (b == null) {
            return failed;
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.WIFI, caller);
        call.data = request;
        try {
            BrokerCodec.Message reply = b.call(call, CALL_TIMEOUT_MS);
            if (reply.kind != BrokerCodec.WIFI_REPLY) {
                return failed;
            }
            return WifiWire.decodeResponse(op, reply.data);
        } catch (IOException | RuntimeException | WifiWire.MalformedException e) {
            Slog.w(TAG, "Wi-Fi request " + op + " failed: " + e.getMessage());
            return failed;
        }
    }

    /**
     * {@link WifiWire#ON}, {@code OFF} or {@code ABSENT}; -1 when Windows
     * does not say.
     */
    int state() {
        WifiWire.Response r = ask(SYSTEM, WifiWire.OP_STATE, WifiWire.plain(WifiWire.OP_STATE));
        return r.status == 0 ? r.state : -1;
    }

    /**
     * The network {@code caller} is on; null for none, or without Windows'
     * location consent, which Windows may ask the user for now. So it is
     * asked only for an app that may know the network.
     */
    WifiWire.Current connection(BrokerCodec.Caller caller) {
        return ask(caller, WifiWire.OP_CONNECTION, WifiWire.plain(WifiWire.OP_CONNECTION)).current;
    }

    /** Starts a scan; false when there is none. */
    boolean scan(BrokerCodec.Caller caller) {
        return ask(caller, WifiWire.OP_SCAN, WifiWire.plain(WifiWire.OP_SCAN)).status == 0;
    }

    WifiWire.Response results(BrokerCodec.Caller caller) {
        return ask(caller, WifiWire.OP_RESULTS, WifiWire.plain(WifiWire.OP_RESULTS));
    }

    /** Asks for a network; {@code joiner} hears how it goes. Its number. */
    int join(BrokerCodec.Caller caller, WifiWire.Join join, Joiner joiner) {
        int id;
        synchronized (mJoins) {
            id = mNextId;
            mNextId = id == Integer.MAX_VALUE ? 1 : id + 1;
            mJoins.put(id, joiner);
        }
        int status;
        try {
            status = ask(caller, WifiWire.OP_JOIN, WifiWire.join(id, join)).status;
        } catch (IllegalArgumentException e) {
            // A name or key that is too long to be one.
            status = -WifiWire.EINVAL;
        }
        if (status != 0) {
            // sysd may have it all the same (a late answer).
            leave(id);
            mHandler.post(() -> joiner.ended(WifiWire.FAILED));
        }
        return id;
    }

    /** Lets a network go; its joiner hears nothing more. */
    void leave(int id) {
        synchronized (mJoins) {
            mJoins.remove(id);
        }
        ask(SYSTEM, WifiWire.OP_LEAVE, WifiWire.leave(id));
    }

    private void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.WIFI_EVENT) {
            return;
        }
        WifiWire.Event e;
        try {
            e = WifiWire.decodeEvent(m.data);
        } catch (WifiWire.MalformedException ex) {
            Slog.w(TAG, "bad Wi-Fi event");
            return;
        }
        mHandler.post(() -> dispatch(e));
    }

    private void dispatch(WifiWire.Event e) {
        switch (e.kind) {
            case WifiWire.EV_SCANNED:
                for (Listener l : mListeners) {
                    l.scanned(e.ok);
                }
                return;
            case WifiWire.EV_CHANGED:
                for (Listener l : mListeners) {
                    l.changed();
                }
                return;
            default:
                break;
        }
        Joiner j;
        synchronized (mJoins) {
            j = e.kind == WifiWire.EV_JOINED ? mJoins.get(e.id) : mJoins.remove(e.id);
        }
        if (j == null) {
            return;
        }
        if (e.kind == WifiWire.EV_JOINED) {
            j.joined();
        } else {
            j.ended(e.kind == WifiWire.EV_UNAVAILABLE ? e.reason : 0);
        }
    }
}
