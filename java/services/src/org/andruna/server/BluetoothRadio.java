package org.andruna.server;

import android.Manifest;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.os.Binder;
import android.os.Build;
import android.os.Process;
import android.util.Slog;

import java.io.IOException;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.Consumer;

/**
 * The PC's Bluetooth radio as the system server's Bluetooth services see it
 * (ADR 0135): requests to sysd over the broker channel (sysd owns the
 * radio; app processes never open it), sysd's events, and Android's
 * permission rules for Bluetooth.
 *
 * <p>Permissions, as Android's Bluetooth stack checks them: an app
 * targeting API 31 or later needs {@code BLUETOOTH_SCAN} to scan and
 * {@code BLUETOOTH_CONNECT} to connect, list bonded devices or read the
 * adapter's name (runtime permissions, ADR 0134); an older app needs
 * {@code BLUETOOTH_ADMIN} / {@code BLUETOOTH} (granted at install) and gets
 * scan results only with location ({@code ACCESS_FINE_LOCATION} from API
 * 29, fine or coarse before).
 */
public final class BluetoothRadio {
    private static final String TAG = "AndrunaBluetooth";

    static final String SCAN = "android.permission.BLUETOOTH_SCAN";
    static final String CONNECT = "android.permission.BLUETOOTH_CONNECT";
    static final String LEGACY = Manifest.permission.BLUETOOTH;
    static final String ADMIN = Manifest.permission.BLUETOOTH_ADMIN;

    private final Control mControl;
    private final Packages mPackages;
    private final CopyOnWriteArrayList<Consumer<BluetoothWire.Event>> mListeners =
            new CopyOnWriteArrayList<>();
    private final Consumer<BrokerCodec.Message> mNoticeListener = this::onNotice;
    private Broker mNoticeSource;
    /** The adapter's state: {@link BluetoothWire#ABSENT}, OFF or ON. */
    private volatile int mState;
    private volatile String mName;

    BluetoothRadio(Control control, Packages packages) {
        mControl = control;
        mPackages = packages;
        Control.BluetoothSpec b = control.bluetooth();
        mState = b == null || !b.present() ? BluetoothWire.ABSENT
                : b.state.equals("on") ? BluetoothWire.ON : BluetoothWire.OFF;
    }

    /** Whether the PC has a radio (bluetooth_manager runs only then). */
    boolean present() {
        return mState != BluetoothWire.ABSENT;
    }

    boolean on() {
        return mState == BluetoothWire.ON;
    }

    void addListener(Consumer<BluetoothWire.Event> l) {
        mListeners.add(l);
        broker(0);
    }

    // --- sysd ----------------------------------------------------------------

    private Broker broker(long waitMs) {
        Broker b = Broker.get(waitMs);
        if (b != null) {
            synchronized (this) {
                if (mNoticeSource != b) {
                    mNoticeSource = b;
                    b.addNoticeListener(mNoticeListener);
                }
            }
        }
        return b;
    }

    private void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.BLUETOOTH_EVENT) {
            return;
        }
        BluetoothWire.Event e;
        try {
            e = BluetoothWire.decodeEvent(m.data);
        } catch (BluetoothWire.MalformedException ex) {
            Slog.w(TAG, "bad Bluetooth event");
            return;
        }
        if (e.kind == BluetoothWire.EV_ADAPTER) {
            mState = e.state;
        }
        tell(e);
    }

    /**
     * Follows the radio from here on: sysd watches it from the first
     * question about it, and it may have changed since this server was given
     * its state.
     */
    void follow() {
        Thread t = new Thread(() -> {
            BluetoothWire.Info i = info();
            if (i == null) {
                Slog.w(TAG, "the Bluetooth radio's state is not known");
                return;
            }
            BluetoothWire.Event e = new BluetoothWire.Event();
            e.kind = BluetoothWire.EV_ADAPTER;
            e.state = i.state;
            tell(e);
        }, "bluetooth-state");
        t.setDaemon(true);
        t.start();
    }

    private void tell(BluetoothWire.Event e) {
        for (Consumer<BluetoothWire.Event> l : mListeners) {
            try {
                l.accept(e);
            } catch (RuntimeException ex) {
                Slog.w(TAG, "Bluetooth listener failed", ex);
            }
        }
    }

    /**
     * One request to sysd for {@code uid}'s {@code pkg}; the response, or a
     * response with status -EIO when sysd cannot be asked.
     */
    BluetoothWire.Response ask(int uid, String pkg, int op, byte[] request) {
        BluetoothWire.Response failed = new BluetoothWire.Response();
        failed.status = -5;
        Broker b = broker(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            return failed;
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.BLUETOOTH,
                new BrokerCodec.Caller(uid, pkg != null ? pkg : "android"));
        call.data = request;
        try {
            BrokerCodec.Message reply = b.call(call, 0);
            if (reply.kind != BrokerCodec.BLUETOOTH_REPLY) {
                return failed;
            }
            return BluetoothWire.decodeResponse(op, reply.data);
        } catch (IOException | RuntimeException | BluetoothWire.MalformedException e) {
            Slog.w(TAG, "Bluetooth request " + op + " failed: " + e.getMessage());
            return failed;
        }
    }

    /** The adapter's facts from sysd (its name, the PC's); null on failure. */
    BluetoothWire.Info info() {
        BluetoothWire.Response r = ask(Process.SYSTEM_UID, "android", BluetoothWire.OP_INFO,
                BluetoothWire.info());
        if (r.status != 0 || r.info == null) {
            return null;
        }
        mState = r.info.state;
        mName = r.info.name;
        return r.info;
    }

    String name() {
        String n = mName;
        if (n == null) {
            BluetoothWire.Info i = info();
            n = i != null ? i.name : "";
        }
        return n;
    }

    // --- devices ---------------------------------------------------------------

    /** A device object for {@code address} as the framework makes them. */
    static BluetoothDevice device(long address, boolean random) {
        return new BluetoothDevice(BluetoothAdapter.getDefaultAdapter(),
                BluetoothWire.address(address),
                random ? BluetoothDevice.ADDRESS_TYPE_RANDOM : BluetoothDevice.ADDRESS_TYPE_PUBLIC);
    }

    // --- permissions -----------------------------------------------------------

    /** The lowest target SDK of the packages of {@code uid}. */
    int targetSdk(int uid) {
        if (uid < Process.FIRST_APPLICATION_UID) {
            return Build.VERSION.SDK_INT;
        }
        int t = Integer.MAX_VALUE;
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            ApplicationInfo ai = mPackages.applicationInfo(p.name, 0);
            if (ai != null) {
                t = Math.min(t, ai.targetSdkVersion);
            }
        }
        return t == Integer.MAX_VALUE ? Build.VERSION.SDK_INT : t;
    }

    /** The first package of {@code uid} (the caller sysd is told). */
    String packageOf(int uid) {
        List<Control.Pkg> pkgs = mControl.packagesForUid(uid);
        return pkgs.isEmpty() ? "android" : pkgs.get(0).name;
    }

    private static boolean holds(String permission, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED;
    }

    private void require(String permission, int uid, String what) {
        if (!holds(permission, uid)) {
            throw new SecurityException("Need " + permission + " permission for "
                    + "AttributionSource { uid = " + uid + " }: " + what);
        }
    }

    /** Connecting, bonded devices, names: BLUETOOTH_CONNECT (31+) or BLUETOOTH. */
    void enforceConnect(String what) {
        int uid = Binder.getCallingUid();
        require(targetSdk(uid) >= Build.VERSION_CODES.S ? CONNECT : LEGACY, uid, what);
    }

    /** Scanning: BLUETOOTH_SCAN (31+) or BLUETOOTH_ADMIN. */
    void enforceScan(String what) {
        int uid = Binder.getCallingUid();
        require(targetSdk(uid) >= Build.VERSION_CODES.S ? SCAN : ADMIN, uid, what);
    }

    /** Whether {@code uid} may have what {@link #enforceConnect} guards. */
    boolean mayConnect(int uid) {
        return holds(targetSdk(uid) >= Build.VERSION_CODES.S ? CONNECT : LEGACY, uid);
    }

    /** Whether {@code uid} may hear that a scan starts and ends. */
    boolean mayScan(int uid) {
        return holds(targetSdk(uid) >= Build.VERSION_CODES.S ? SCAN : LEGACY, uid);
    }

    /** Whether scan results may reach {@code uid} (location before API 31). */
    boolean mayReceiveScanResults(int uid) {
        int t = targetSdk(uid);
        if (t >= Build.VERSION_CODES.S) {
            return holds(SCAN, uid);
        }
        if (holds(Manifest.permission.ACCESS_FINE_LOCATION, uid)) {
            return true;
        }
        return t < Build.VERSION_CODES.Q
                && holds(Manifest.permission.ACCESS_COARSE_LOCATION, uid);
    }
}
