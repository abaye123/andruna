package org.andruna.server;

import android.Manifest;
import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.nfc.ErrorCodes;
import android.nfc.IAppCallback;
import android.nfc.INfcAdapter;
import android.nfc.INfcCardEmulation;
import android.nfc.INfcFCardEmulation;
import android.nfc.INfcTag;
import android.nfc.IT4tNdefNfcee;
import android.nfc.NfcAdapter;
import android.nfc.Tag;
import android.nfc.TechListParcel;
import android.nfc.TransceiveResult;
import android.nfc.tech.IsoDep;
import android.nfc.tech.NfcA;
import android.nfc.tech.NfcB;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedINfcAdapter;
import org.andruna.server.gen.UnsupportedINfcTag;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Consumer;

/**
 * NFC on a contactless PC/SC reader of the PC, {@code nfc} (ADR 0230): the
 * service behind {@link NfcAdapter}. sysd owns the reader (andruna-nfc);
 * app processes never open it.
 *
 * <p>It runs only when a contactless reader was connected at the system
 * server's start, which is also when {@code android.hardware.nfc} is
 * declared. When the reader is unplugged later, NFC is off
 * ({@link NfcAdapter#STATE_OFF}) until one is back.
 *
 * <p>A card goes to the app whose window has the focus, when it asked for
 * cards: its reader mode, else its foreground dispatch. Only that app may
 * talk to the card. A card found while the app has no focus waits for it.
 *
 * <p>Not done (docs/plan/quality-debt.md): NDEF, card emulation, starting
 * apps by a card, and commands other than IsoDep's.
 */
public final class NfcService extends UnsupportedINfcAdapter {
    private static final String TAG = "AndrunaNfc";
    public static final String NAME = "nfc";

    /** {@code IsoDep}'s timeout until an app sets one. */
    private static final int DEFAULT_TIMEOUT_MS = 1000;
    private static final int MAX_TIMEOUT_MS = 60_000;
    /** The longest command: a short APDU's 261 bytes; type A and B frames 253. */
    private static final int MAX_ISO_DEP = 261;
    private static final int MAX_FRAME = 253;

    /** What an app asked for: reader mode or foreground dispatch. */
    private static final class Ask {
        final int uid;
        /** The task window of the activity that asked (ADR 0270): it gets the cards. */
        final ProcessRun window;
        final String packageName;
        /** Reader mode: the activity's token of it. */
        IBinder token;
        IAppCallback callback;
        int flags;
        /** Foreground dispatch. */
        PendingIntent intent;
        IntentFilter[] filters;
        String[][] techLists;

        Ask(int uid, ProcessRun window, String packageName) {
            this.uid = uid;
            this.window = window;
            this.packageName = packageName;
        }
    }

    /** The card last found. */
    private static final class Card {
        NfcWire.Event info;
        long cookie;
        Tag tag;
        volatile boolean lost;
        /** Who got it; null while nobody did. */
        Ask owner;
        /** The connected {@code TagTechnology}; -1 for none. */
        volatile int connected = -1;
        volatile int timeoutMs = DEFAULT_TIMEOUT_MS;
    }

    private final Control mControl;
    private final Coverage mCoverage;
    private final TagService mTags = new TagService();
    /** Changes of who gets cards and sysd's events, one at a time. */
    private final ExecutorService mWork = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "andruna-nfc");
        t.setDaemon(true);
        return t;
    });
    private final Object mLock = new Object();
    /** By task window. */
    private final Map<ProcessRun, Ask> mReaders = new HashMap<>();
    private final Map<ProcessRun, Ask> mDispatches = new HashMap<>();
    /** The app sysd looks for cards for; null: it does not look. */
    private Ask mTarget;
    private Card mCard;
    private long mCookie;
    /** A reader was there at the start, or this service would not run. */
    private volatile int mReaderCount = 1;
    private Broker mNoticeSource;
    private volatile Consumer<Intent> mBroadcaster;

    /** The number of the task window whose activity calls from a process. */
    interface Windows {
        int calling(int pid, boolean asks);
    }

    private volatile Windows mWindows = (pid, asks) -> ProcessRun.FIRST_WINDOW;

    void setWindows(Windows w) {
        mWindows = w;
    }

    public NfcService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), INfcAdapter.Stub.class);
        control.addTaskListener(new Control.TaskListener() {
            @Override
            public void onTaskDisplay(ProcessRun run, Control.DisplaySpec display) {}

            @Override
            public void onTaskConfig(ProcessRun run, TaskConfig config) {}

            @Override
            public void onWindowState(ProcessRun run, Lifecycle.Window state) {
                if (state == Lifecycle.Window.FOCUSED) {
                    mWork.execute(NfcService.this::focused);
                }
            }
        });
        control.addWindowClosedListener(window -> gone(window::equals));
        // The readers as they are, and their events from now on.
        mWork.execute(() -> {
            NfcWire.Response r = ask(null, NfcWire.OP_INFO, NfcWire.info(), 0);
            if (r.status == 0) {
                readers(r.readers);
            }
        });
    }

    void setBroadcaster(Consumer<Intent> b) {
        mBroadcaster = b;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    // --- sysd ----------------------------------------------------------------

    /** One request to sysd for {@code who}; status -EIO when it cannot be asked. */
    private NfcWire.Response ask(Ask who, int op, byte[] request, int timeoutMs) {
        NfcWire.Response failed = new NfcWire.Response();
        failed.status = -NfcWire.EIO;
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            return failed;
        }
        synchronized (mLock) {
            if (mNoticeSource != b) {
                mNoticeSource = b;
                b.addNoticeListener(this::onNotice);
            }
        }
        BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.NFC, who != null
                ? new BrokerCodec.Caller(who.uid, who.packageName)
                : new BrokerCodec.Caller(Process.SYSTEM_UID, "android"));
        call.data = request;
        try {
            BrokerCodec.Message reply = b.call(call, Broker.CALL_TIMEOUT_MS + timeoutMs);
            return reply.kind == BrokerCodec.NFC_REPLY
                    ? NfcWire.decodeResponse(op, reply.data) : failed;
        } catch (IOException | RuntimeException | NfcWire.MalformedException e) {
            Slog.w(TAG, "NFC request " + op + " failed: " + e.getMessage());
            return failed;
        }
    }

    private void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.NFC_EVENT) {
            return;
        }
        NfcWire.Event e;
        try {
            e = NfcWire.decodeEvent(m.data);
        } catch (NfcWire.MalformedException ex) {
            Slog.w(TAG, "bad NFC event");
            return;
        }
        mWork.execute(() -> {
            switch (e.kind) {
                case NfcWire.EV_READERS -> readers(e.readers);
                case NfcWire.EV_TAG -> found(e);
                default -> removed(e.tag);
            }
        });
    }

    private void readers(int count) {
        int before = getState();
        mReaderCount = count;
        int now = getState();
        Consumer<Intent> b = mBroadcaster;
        if (now != before && b != null) {
            Slog.i(TAG, "NFC is " + (now == NfcAdapter.STATE_ON ? "on" : "off"));
            b.accept(new Intent(NfcAdapter.ACTION_ADAPTER_STATE_CHANGED)
                    .putExtra(NfcAdapter.EXTRA_ADAPTER_STATE, now));
        }
    }

    // --- who gets cards --------------------------------------------------------

    private boolean hasFocus(Ask a) {
        return mControl.runs().of(a.window.pid) != null
                && mControl.windowState(a.window) == Lifecycle.Window.FOCUSED;
    }

    /** What was asked for in the window with the focus: its reader mode first. */
    private Ask wanted() {
        List<Ask> all = new ArrayList<>(mReaders.values());
        all.addAll(mDispatches.values());
        for (Ask a : all) {
            if (hasFocus(a)) {
                return a;
            }
        }
        return null;
    }

    /** A window got the focus: its app's cards, or the one that waited. */
    private void focused() {
        Ask next;
        Card waiting;
        synchronized (mLock) {
            next = wanted();
            if (next == null) {
                return;
            }
            waiting = next == mTarget ? mCard : null;
            if (next == mTarget && (waiting == null || waiting.owner != null)) {
                return;
            }
        }
        if (waiting != null) {
            deliver(waiting);
        } else {
            poll(next);
        }
    }

    /** The window asks for {@code now}. */
    private void asked(Map<ProcessRun, Ask> map, Ask now) {
        Ask old;
        synchronized (mLock) {
            old = map.put(now.window, now);
        }
        changed(old);
    }

    /** {@code old} is not asked for any more. */
    private void dropped(Map<ProcessRun, Ask> map, Ask old) {
        synchronized (mLock) {
            if (old == null || !map.remove(old.window, old)) {
                return;
            }
        }
        changed(old);
    }

    /** What is asked for changed; {@code old}, or null, is no more. */
    private void changed(Ask old) {
        Ask next;
        synchronized (mLock) {
            next = wanted();
            // An app without the focus changes nothing, unless cards were
            // looked for on its behalf.
            if (next == mTarget || next == null && mTarget != old) {
                return;
            }
        }
        poll(next);
    }

    /**
     * Looks for cards for {@code target}, or stops for null.
     *
     * <p>As on a phone, starting or ending reader mode finds a card that is
     * still there again, as a new tag, and a foreground dispatch does not:
     * the dispatch itself pauses and resumes the app, which ends and starts
     * its foreground dispatch, and would get the same card forever.
     */
    private void poll(Ask target) {
        boolean again = false;
        Card waiting = null;
        synchronized (mLock) {
            mTarget = target;
            if (target != null && mCard != null && !mCard.lost) {
                again = target.callback != null
                        || mCard.owner != null && mCard.owner.callback != null;
                if (again) {
                    mCard.lost = true;
                } else if (mCard.owner == null) {
                    waiting = mCard;
                }
            }
        }
        NfcWire.Response r = ask(target, NfcWire.OP_POLL,
                NfcWire.poll(target != null, again), 0);
        if (r.status != 0) {
            Slog.w(TAG, "polling failed: " + r.status);
        }
        if (waiting != null) {
            deliver(waiting);
        }
    }

    private void found(NfcWire.Event e) {
        int[] techs = NfcRules.techs(e.cardKind, e.isoDep);
        if (techs.length == 0) {
            Slog.i(TAG, "a card of a type that is not supported");
            return;
        }
        Bundle[] extras = new Bundle[techs.length];
        for (int i = 0; i < techs.length; i++) {
            Bundle x = new Bundle();
            switch (techs[i]) {
                case NfcRules.ISO_DEP -> {
                    if (e.cardKind == NfcWire.KIND_A) {
                        x.putByteArray(IsoDep.EXTRA_HIST_BYTES, e.historical);
                    } else {
                        // PC/SC does not give the answer to ATTRIB.
                        x.putByteArray(IsoDep.EXTRA_HI_LAYER_RESP, new byte[0]);
                    }
                }
                case NfcRules.NFC_A -> {
                    // PC/SC gives neither: the SAK says what is known
                    // (ISO 14443-4 or not), the ATQA is empty.
                    x.putShort(NfcA.EXTRA_SAK, (short) (e.isoDep ? 0x20 : 0));
                    x.putByteArray(NfcA.EXTRA_ATQA, new byte[0]);
                }
                default -> {
                    x.putByteArray(NfcB.EXTRA_APPDATA, e.appData);
                    x.putByteArray(NfcB.EXTRA_PROTINFO, e.protInfo);
                }
            }
            extras[i] = x;
        }
        Card c = new Card();
        c.info = e;
        synchronized (mLock) {
            c.cookie = ++mCookie;
            c.tag = new Tag(e.uid, techs, extras, e.tag, c.cookie, mTags);
            mCard = c;
        }
        deliver(c);
    }

    /** Gives {@code c} to the app with the focus, when it asked for such a card. */
    private void deliver(Card c) {
        Ask a;
        synchronized (mLock) {
            a = mTarget;
            if (a == null || c.lost || !hasFocus(a)
                    || a.callback != null && !NfcRules.readerWants(a.flags, c.info.cardKind)) {
                return;
            }
            c.owner = a;
        }
        if (a.callback != null) {
            try {
                a.callback.onTagDiscovered(c.tag);
            } catch (RemoteException e) {
                // The app is gone; processDied ends its reader mode.
            }
            return;
        }
        Intent tech = new Intent(NfcAdapter.ACTION_TECH_DISCOVERED);
        Intent tag = new Intent(NfcAdapter.ACTION_TAG_DISCOVERED);
        for (Intent i : new Intent[] {tech, tag}) {
            i.putExtra(NfcAdapter.EXTRA_TAG, c.tag);
            i.putExtra(NfcAdapter.EXTRA_ID, c.tag.getId());
        }
        Intent fill = NfcRules.techMatch(c.tag.getTechList(), a.techLists) ? tech
                : filterMatch(a, tag) ? tag : null;
        IntentSenders.Sender s = IntentSenders.of(a.intent.getTarget());
        if (fill == null || s == null
                || s.dispatch(0, fill, null, null, null) == ActivityManager.START_CANCELED) {
            synchronized (mLock) {
                c.owner = null;
            }
        }
    }

    /** As Android: a dispatch without filters and technology lists gets every tag. */
    private static boolean filterMatch(Ask a, Intent tag) {
        if (a.filters == null) {
            return a.techLists == null;
        }
        for (IntentFilter f : a.filters) {
            if (f != null && f.match(null, tag, false, TAG) >= 0) {
                return true;
            }
        }
        return false;
    }

    private void removed(int tag) {
        Card c;
        synchronized (mLock) {
            c = mCard;
            if (c == null || c.info.tag != tag || c.lost) {
                return;
            }
            c.lost = true;
        }
        Ask a = c.owner;
        if (a != null && a.callback != null) {
            try {
                a.callback.onTagLost(c.tag);
            } catch (RemoteException e) {
                // The app is gone.
            }
        }
    }

    /** The process {@code pid} ended: what it asked for ends with it. */
    void processDied(int pid) {
        gone(window -> window.pid == pid);
    }

    /** The windows are gone, and what was asked for in them. */
    private void gone(java.util.function.Predicate<ProcessRun> which) {
        mWork.execute(() -> {
            for (Map<ProcessRun, Ask> m : List.of(mReaders, mDispatches)) {
                List<Ask> gone = new ArrayList<>();
                synchronized (mLock) {
                    for (Ask a : m.values()) {
                        if (which.test(a.window)) {
                            gone.add(a);
                        }
                    }
                }
                for (Ask a : gone) {
                    dropped(m, a);
                }
            }
        });
    }

    // --- INfcAdapter -------------------------------------------------------------

    private static void enforcePermission() {
        int uid = Binder.getCallingUid();
        if (Permissions.check(Manifest.permission.NFC, uid) != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("NFC permission required: Neither user " + uid
                    + " nor current process has android.permission.NFC.");
        }
    }

    @Override
    public INfcTag getNfcTagInterface() {
        return mTags;
    }

    /** No card emulation: {@code android.hardware.nfc.hce} is not declared. */
    @Override
    public INfcCardEmulation getNfcCardEmulationInterface() {
        return null;
    }

    @Override
    public INfcFCardEmulation getNfcFCardEmulationInterface() {
        return null;
    }

    @Override
    public IT4tNdefNfcee getT4tNdefNfceeInterface() {
        return null;
    }

    @Override
    public int getState() {
        return mReaderCount > 0 ? NfcAdapter.STATE_ON : NfcAdapter.STATE_OFF;
    }

    @Override
    public void verifyNfcPermission() {
        enforcePermission();
    }

    /** The app's callback for cards comes with each reader mode. */
    @Override
    public void setAppCallback(IAppCallback callback) {
        enforcePermission();
    }

    /** The caller's task window; null for one that is no app process. */
    private ProcessRun window(boolean asks) {
        int pid = Binder.getCallingPid();
        ProcessRun run = mControl.runs().of(pid);
        return run != null ? run.inWindow(mWindows.calling(pid, asks)) : null;
    }

    @Override
    public void setReaderMode(IBinder token, IAppCallback callback, int flags, Bundle extras,
            String packageName) {
        enforcePermission();
        // Throws for a package the caller does not run as.
        BrokerCodec.Caller caller = Broker.caller(mControl, packageName);
        int uid = Binder.getCallingUid();
        boolean asks = flags != 0 && callback != null;
        ProcessRun window = window(asks);
        if (window == null) {
            return;
        }
        if (asks) {
            Ask a = new Ask(uid, window, caller.packageName);
            a.token = token;
            a.callback = callback;
            a.flags = flags;
            mWork.execute(() -> asked(mReaders, a));
            return;
        }
        mWork.execute(() -> {
            Ask old = null;
            synchronized (mLock) {
                // The activity's own, in whichever window it asked.
                for (Ask x : mReaders.values()) {
                    if (x.window.pid == window.pid && java.util.Objects.equals(x.token, token)) {
                        old = x;
                    }
                }
            }
            dropped(mReaders, old);
        });
    }

    @Override
    public void setForegroundDispatch(PendingIntent intent, IntentFilter[] filters,
            TechListParcel techLists) {
        enforcePermission();
        int uid = Binder.getCallingUid();
        ProcessRun window = window(intent != null);
        if (window == null) {
            return;
        }
        if (intent != null) {
            Ask a = new Ask(uid, window, Broker.caller(mControl, null).packageName);
            a.intent = intent;
            a.filters = filters;
            a.techLists = techLists != null ? techLists.getTechLists() : null;
            mWork.execute(() -> asked(mDispatches, a));
            return;
        }
        mWork.execute(() -> {
            Ask old;
            synchronized (mLock) {
                old = mDispatches.get(window);
            }
            dropped(mDispatches, old);
        });
    }

    // --- INfcTag -----------------------------------------------------------------

    /** The card of a {@link Tag}, for the app that got it. */
    private final class TagService extends UnsupportedINfcTag {
        private final Coverage mTagCoverage =
                new Coverage(NAME + ".tag", getClass(), INfcTag.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (mTagCoverage.unsupported(code)) {
                return false;
            }
            return super.onTransact(code, data, reply, flags);
        }

        /** The last card, when the calling app got it; else null. */
        private Card mine() {
            enforcePermission();
            int uid = Binder.getCallingUid();
            synchronized (mLock) {
                return mCard != null && mCard.owner != null && mCard.owner.uid == uid
                        ? mCard : null;
            }
        }

        /** {@link #mine} when it is the card {@code handle}; else null. */
        private Card card(int handle) {
            Card c = mine();
            return c != null && c.info.tag == handle ? c : null;
        }

        @Override
        public int connect(int handle, int technology) {
            if (!isPresent(handle)) {
                return ErrorCodes.ERROR_DISCONNECT;
            }
            Card c = card(handle);
            if (c == null) {
                return ErrorCodes.ERROR_DISCONNECT;
            }
            for (int t : NfcRules.techs(c.info.cardKind, c.info.isoDep)) {
                if (t == technology) {
                    c.connected = technology;
                    return ErrorCodes.SUCCESS;
                }
            }
            return ErrorCodes.ERROR_NOT_SUPPORTED;
        }

        @Override
        public int reconnect(int handle) {
            Card c = card(handle);
            if (c == null || c.lost) {
                return ErrorCodes.ERROR_DISCONNECT;
            }
            return ask(c.owner, NfcWire.OP_RESET, NfcWire.reset(handle), 0).status == 0
                    ? ErrorCodes.SUCCESS : ErrorCodes.ERROR_DISCONNECT;
        }

        @Override
        public int[] getTechList(int handle) {
            Card c = card(handle);
            return c != null ? NfcRules.techs(c.info.cardKind, c.info.isoDep) : null;
        }

        @Override
        public boolean isPresent(int handle) {
            Card c = card(handle);
            return c != null && !c.lost && ask(c.owner, NfcWire.OP_PRESENT,
                    NfcWire.present(handle), 0).status == 0;
        }

        @Override
        public TransceiveResult transceive(int handle, byte[] data, boolean raw) {
            Card c = card(handle);
            if (c == null || data == null) {
                return null;
            }
            if (data.length > getMaxTransceiveLength(c.connected)) {
                return new TransceiveResult(TransceiveResult.RESULT_EXCEEDED_LENGTH, null);
            }
            if (c.lost) {
                return new TransceiveResult(TransceiveResult.RESULT_TAGLOST, null);
            }
            // PC/SC carries APDUs, not the frames of ISO 14443-3.
            if (c.connected != NfcRules.ISO_DEP) {
                return new TransceiveResult(TransceiveResult.RESULT_FAILURE, null);
            }
            NfcWire.Response r = ask(c.owner, NfcWire.OP_TRANSCEIVE,
                    NfcWire.transceive(handle, c.timeoutMs, data), c.timeoutMs);
            if (r.status == 0) {
                return new TransceiveResult(TransceiveResult.RESULT_SUCCESS, r.data);
            }
            return new TransceiveResult(r.status == -NfcWire.ENODEV
                    ? TransceiveResult.RESULT_TAGLOST : TransceiveResult.RESULT_FAILURE, null);
        }

        @Override
        public int setTimeout(int technology, int timeout) {
            Card c = mine();
            if (c == null || timeout <= 0) {
                return ErrorCodes.ERROR_INVALID_PARAM;
            }
            if (technology == NfcRules.ISO_DEP) {
                c.timeoutMs = Math.min(timeout, MAX_TIMEOUT_MS);
            }
            return ErrorCodes.SUCCESS;
        }

        @Override
        public int getTimeout(int technology) {
            Card c = mine();
            return c != null ? c.timeoutMs : DEFAULT_TIMEOUT_MS;
        }

        @Override
        public void resetTimeouts() {
            Card c = mine();
            if (c != null) {
                c.timeoutMs = DEFAULT_TIMEOUT_MS;
            }
        }

        @Override
        public int getMaxTransceiveLength(int technology) {
            return technology == NfcRules.ISO_DEP ? MAX_ISO_DEP : MAX_FRAME;
        }

        @Override
        public boolean getExtendedLengthApdusSupported() {
            return false;
        }

        @Override
        public boolean isTagUpToDate(long cookie) {
            synchronized (mLock) {
                return mCard != null && mCard.cookie == cookie;
            }
        }
    }
}
