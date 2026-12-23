package org.andruna.server;

import android.accounts.Account;
import android.app.IBinderSession;
import android.app.IServiceConnection;
import android.content.ComponentName;
import android.content.ContentResolver;
import android.content.ISyncAdapter;
import android.content.ISyncAdapterUnsyncableAccountCallback;
import android.content.ISyncContext;
import android.content.ISyncStatusObserver;
import android.content.Intent;
import android.content.PeriodicSync;
import android.content.SyncAdapterType;
import android.content.SyncInfo;
import android.content.SyncRequest;
import android.content.SyncResult;
import android.content.SyncStatusInfo;
import android.content.pm.PackageManager;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.function.Consumer;

/**
 * Background sync of accounts (ADR 0246): the sync half of Android's
 * ContentService. {@link SyncEngine} decides what runs; this class knows the
 * callers, binds the adapters ({@code android.content.SyncAdapter} services)
 * and keeps the state in sysd. It runs only while Andruna runs, and keeps
 * neither the PC awake nor a process alive beyond the sync.
 *
 * <p>A caller reaches the accounts it sees, no other: for an account it does
 * not see, a request does nothing and an answer is the one for no account.
 */
final class SyncService implements SyncEngine.Host {
    private static final String TAG = "AndrunaSync";
    private static final String ACTION = "android.content.SyncAdapter";
    private static final String READ_SETTINGS = "android.permission.READ_SYNC_SETTINGS";
    private static final String WRITE_SETTINGS = "android.permission.WRITE_SYNC_SETTINGS";
    private static final String READ_STATS = "android.permission.READ_SYNC_STATS";
    /** Until the adapter's service is bound; its process may have to start. */
    private static final long BIND_TIMEOUT_MS = 90_000;
    /** The longest sync. */
    private static final long RUN_TIMEOUT_MS = 30 * 60_000;
    /** After sysd did not answer. */
    private static final long RETRY_MS = 60_000;
    /** The clock of the handler stops while the PC sleeps: look again by then. */
    private static final long MAX_SLEEP_MS = 5 * 60_000;

    private final Control mControl;
    private final AccountManagerService mAccounts;
    private final AccountSession.Services mBindings;
    private final Consumer<Intent> mBroadcast;
    private final Handler mHandler;
    private final RemoteCallbackList<ISyncStatusObserver> mObservers =
            new RemoteCallbackList<>();
    /** Held while the world is read and applied; taken before this one's lock. */
    private final Object mRefreshing = new Object();
    /** Guarded by this. */
    private final SyncEngine mEngine = new SyncEngine(this);
    private final Map<SyncEngine.Run, Active> mActive = new HashMap<>();
    /** The kept state was read: before it, nothing is written. */
    private boolean mLoaded;
    private boolean mSaving;
    private int mChanged;
    private final Runnable mTick = this::tick;
    private final Runnable mRefresh = this::refreshLater;

    SyncService(Control control, AccountManagerService accounts,
            AccountSession.Services bindings, Consumer<Intent> broadcast) {
        mControl = control;
        mAccounts = accounts;
        mBindings = bindings;
        mBroadcast = broadcast;
        HandlerThread t = new HandlerThread("andruna-sync");
        t.start();
        mHandler = new Handler(t.getLooper());
    }

    /** Once the services are registered: what waited since the last run goes on. */
    void start() {
        mAccounts.addChangeListener(this::changed);
        mControl.addNetworkListener(n -> look());
        changed();
    }

    /** The accounts, or the apps, changed. */
    void changed() {
        mHandler.removeCallbacks(mRefresh);
        mHandler.post(mRefresh);
    }

    private void refreshLater() {
        try {
            refresh();
        } catch (RuntimeException e) {
            // What it knew stays: "not known" is not "gone".
            Slog.w(TAG, "the accounts are not known: " + e.getMessage());
            mHandler.removeCallbacks(mRefresh);
            mHandler.postDelayed(mRefresh, RETRY_MS);
        }
    }

    private Set<AccountWire.Account> seenBy(BrokerCodec.Caller caller) {
        AccountWire.Response r = mAccounts.ask(caller, AccountWire.list());
        if (r == null || r.accounts == null) {
            throw new IllegalStateException("no list of accounts");
        }
        return new LinkedHashSet<>(r.accounts);
    }

    /**
     * Reads the kept state (once), the accounts and the adapters from sysd.
     * One after another: an older list is never applied after a newer one.
     */
    private void refresh() {
        synchronized (mRefreshing) {
            refreshNow();
        }
    }

    private void refreshNow() {
        byte[] state = null;
        boolean load;
        synchronized (this) {
            load = !mLoaded;
        }
        if (load) {
            AccountWire.Response r = mAccounts.ask(AccountManagerService.SYSTEM,
                    AccountWire.plain(AccountWire.SYNC_STATE));
            if (r == null || r.value == null) {
                throw new IllegalStateException("no sync state");
            }
            state = r.value;
        }
        // First, and only when both account files can be read: an app that
        // sees none after it really sees none.
        Set<AccountWire.Account> all = seenBy(AccountManagerService.SYSTEM);
        AccountWire.Response r = mAccounts.ask(AccountManagerService.SYSTEM,
                AccountWire.plain(AccountWire.SYNC_ADAPTERS));
        if (r == null || r.syncAdapters == null) {
            throw new IllegalStateException("no list of adapters");
        }
        Map<Integer, Set<AccountWire.Account>> seen = new HashMap<>();
        for (AccountWire.SyncAdapter a : r.syncAdapters) {
            if (!seen.containsKey(a.uid)) {
                Set<AccountWire.Account> of;
                try {
                    of = seenBy(new BrokerCodec.Caller(a.uid, a.packageName));
                } catch (SecurityException e) {
                    // Uninstalled since the list.
                    of = Set.of();
                }
                seen.put(a.uid, of);
            }
        }
        SyncEngine.World world = new SyncEngine.World(all, r.syncAdapters, seen);
        synchronized (this) {
            if (!mLoaded) {
                if (state.length > 0) {
                    try {
                        mEngine.decode(state, now(), System.currentTimeMillis());
                    } catch (IOException e) {
                        // Not written over: the calls fail, as ADR 0246 says.
                        throw new IllegalStateException("the kept syncs cannot be read: "
                                + e.getMessage());
                    }
                }
                mLoaded = true;
            }
            mEngine.setWorld(world, now(), System.currentTimeMillis());
        }
        look();
    }

    private static long now() {
        return SystemClock.elapsedRealtime();
    }

    /** Looks what may run, on the handler's thread. */
    private void look() {
        mHandler.removeCallbacks(mTick);
        mHandler.post(mTick);
    }

    private void tick() {
        List<NetworkState> n = mControl.networks();
        Control.PowerSpec power = mControl.power();
        boolean network = !n.isEmpty() && n.get(0).validated();
        SyncEngine.Conditions c = new SyncEngine.Conditions(network,
                network && n.get(0).metered,
                JobConstraints.charging(power != null, power != null && power.ac));
        long now = now();
        long wake;
        synchronized (this) {
            if (!mLoaded) {
                return;
            }
            wake = mEngine.tick(now, System.currentTimeMillis(), c);
        }
        mHandler.removeCallbacks(mTick);
        if (wake != Long.MAX_VALUE) {
            mHandler.postDelayed(mTick, Math.max(1, Math.min(wake - now, MAX_SLEEP_MS)));
        }
    }

    // --- the engine's host, with the lock held ------------------------------------

    @Override
    public void start(SyncEngine.Run run) {
        Active a = new Active(run);
        mActive.put(run, a);
        mHandler.post(a::bind);
    }

    @Override
    public void cancel(SyncEngine.Run run) {
        Active a = mActive.remove(run);
        if (a != null) {
            mHandler.post(() -> a.close(true));
        }
    }

    @Override
    public void save() {
        if (!mSaving) {
            mSaving = true;
            mHandler.post(this::write);
        }
    }

    private void write() {
        byte[] state;
        synchronized (this) {
            mSaving = false;
            if (!mLoaded) {
                return;
            }
            try {
                state = mEngine.encode(now(), System.currentTimeMillis());
            } catch (RuntimeException e) {
                Slog.e(TAG, "the syncs cannot be kept", e);
                return;
            }
        }
        try {
            mAccounts.ask(AccountManagerService.SYSTEM, AccountWire.setSyncState(state));
        } catch (RuntimeException e) {
            Slog.w(TAG, "the syncs are not kept, tried again: " + e.getMessage());
            synchronized (this) {
                if (!mSaving) {
                    mSaving = true;
                    mHandler.postDelayed(this::write, RETRY_MS);
                }
            }
        }
    }

    @Override
    public void changed(int which) {
        if (mChanged == 0) {
            mHandler.post(this::tell);
        }
        mChanged |= which;
    }

    private void tell() {
        int which;
        synchronized (this) {
            which = mChanged;
            mChanged = 0;
        }
        for (int i = mObservers.beginBroadcast() - 1; i >= 0; i--) {
            int mask = (Integer) mObservers.getBroadcastCookie(i);
            // One kind a call, as Android tells them.
            for (int kind = 1; kind <= SyncEngine.CHANGED_STATUS; kind <<= 1) {
                if ((which & mask & kind) != 0) {
                    try {
                        mObservers.getBroadcastItem(i).onStatusChanged(kind);
                    } catch (RemoteException | RuntimeException e) {
                        // The list forgets one that is gone; what is no
                        // observer at all is the app's mistake.
                    }
                }
            }
        }
        mObservers.finishBroadcast();
    }

    /** A sync that runs: its binding, and what its adapter reports to. */
    private final class Active extends ISyncContext.Stub {
        final SyncEngine.Run run;
        private final Runnable mBindTimeout = () -> fail("its service is not bound");
        private final Runnable mRunTimeout = () -> fail("it takes too long");
        private final IBinder.DeathRecipient mDeath =
                () -> mHandler.post(() -> fail("its process ended"));
        private final IServiceConnection mConnection = new IServiceConnection.Stub() {
            @Override
            public void connected(ComponentName name, IBinder service, IBinderSession session,
                    boolean dead) {
                mHandler.post(() -> onConnected(dead ? null : service));
            }
        };
        // Used on the handler's thread.
        private IBinder mService;
        private boolean mSyncing;
        private boolean mClosed;

        Active(SyncEngine.Run run) {
            this.run = run;
        }

        private boolean mine() {
            return Binder.getCallingUid() == run.adapter.uid;
        }

        private Account account() {
            AccountWire.Account a = run.op.key.account;
            return new Account(a.name, a.type);
        }

        void bind() {
            if (mClosed) {
                return;
            }
            // The last word before the app hears of the account.
            boolean sees;
            try {
                sees = seenBy(new BrokerCodec.Caller(run.adapter.uid, run.adapter.packageName))
                        .contains(run.op.key.account);
            } catch (SecurityException e) {
                sees = false;
            } catch (RuntimeException e) {
                // Not known is not "no": it is tried again.
                fail("the accounts are not known");
                return;
            }
            if (!sees) {
                end(null);
                changed();
                return;
            }
            Slog.i(TAG, "sync of " + run.op.key.authority + " by " + run.adapter.packageName);
            mHandler.postDelayed(mBindTimeout, BIND_TIMEOUT_MS);
            boolean bound = false;
            try {
                bound = mBindings.bind(
                        new ComponentName(run.adapter.packageName, run.adapter.service), ACTION,
                        mConnection);
            } catch (RuntimeException e) {
                Slog.w(TAG, "bind: " + e.getMessage());
            }
            if (!bound) {
                fail("bind failure");
            }
        }

        private void onConnected(IBinder service) {
            if (mClosed) {
                return;
            }
            if (service == null) {
                fail("disconnected");
                return;
            }
            if (mService != null) {
                return;
            }
            mService = service;
            mHandler.removeCallbacks(mBindTimeout);
            mHandler.postDelayed(mRunTimeout, RUN_TIMEOUT_MS);
            try {
                service.linkToDeath(mDeath, 0);
                if (run.asks) {
                    adapter().onUnsyncableAccount(
                            new ISyncAdapterUnsyncableAccountCallback.Stub() {
                                @Override
                                public void onUnsyncableAccountDone(boolean isReady) {
                                    if (mine()) {
                                        mHandler.post(() -> onReady(isReady));
                                    }
                                }
                            });
                } else {
                    sync(run.op.extras);
                }
            } catch (RemoteException | RuntimeException e) {
                // Also what is no adapter: an app can give any binder.
                fail("its adapter does not answer");
            }
        }

        private ISyncAdapter adapter() {
            return ISyncAdapter.Stub.asInterface(mService);
        }

        private void sync(Map<String, Object> extras) throws RemoteException {
            mSyncing = true;
            adapter().startSync(this, run.op.key.authority, account(), bundle(extras));
        }

        private void onReady(boolean yes) {
            if (mClosed || mSyncing) {
                return;
            }
            Map<String, Object> extras;
            synchronized (SyncService.this) {
                extras = mEngine.ready(run, yes, now(), System.currentTimeMillis());
                if (extras == null) {
                    mActive.remove(run);
                }
            }
            if (extras == null) {
                close(false);
                look();
                return;
            }
            try {
                sync(extras);
            } catch (RemoteException | RuntimeException e) {
                fail("its process ended");
            }
        }

        @Override
        public void sendHeartbeat() {
            // The time limit does not depend on it.
        }

        @Override
        public void onFinished(SyncResult result) {
            if (mine() && result != null) {
                SyncEngine.Result r = SyncService.result(result);
                mHandler.post(() -> end(r));
            }
        }

        private void fail(String why) {
            if (!mClosed) {
                Slog.w(TAG, "sync by " + run.adapter.packageName + ": " + why);
                if (mSyncing) {
                    tellCancelled();
                }
                end(SyncEngine.Result.unreachable());
            }
        }

        /** Its end; null: it did not run at all. */
        private void end(SyncEngine.Result r) {
            if (mClosed) {
                return;
            }
            synchronized (SyncService.this) {
                mActive.remove(run);
                if (r != null) {
                    mEngine.finished(run, r, now(), System.currentTimeMillis());
                } else {
                    mEngine.ready(run, false, now(), System.currentTimeMillis());
                }
            }
            close(false);
            look();
        }

        private void tellCancelled() {
            try {
                adapter().cancelSync(this);
            } catch (RemoteException | RuntimeException e) {
                // Its process is gone.
            }
        }

        /** Lets the adapter's process go. */
        void close(boolean cancelled) {
            if (mClosed) {
                return;
            }
            mClosed = true;
            mHandler.removeCallbacks(mBindTimeout);
            mHandler.removeCallbacks(mRunTimeout);
            if (mService != null) {
                if (cancelled && mSyncing) {
                    tellCancelled();
                }
                AccountSession.unlink(mService, mDeath);
            }
            mBindings.unbind(mConnection);
            look();
        }
    }

    private static SyncEngine.Result result(SyncResult r) {
        SyncEngine.Result out = new SyncEngine.Result();
        out.hardError = r.hasHardError();
        out.softError = r.hasSoftError();
        out.inProgress = r.syncAlreadyInProgress;
        out.tooManyRetries = r.tooManyRetries;
        out.someProgress = r.madeSomeProgress();
        out.fullSync = r.fullSyncRequested;
        out.delayUntilSec = r.delayUntil;
        // SyncManager.syncResultToErrorNumber.
        int error = r.syncAlreadyInProgress ? ContentResolver.SYNC_ERROR_SYNC_ALREADY_IN_PROGRESS
                : r.stats.numAuthExceptions > 0 ? ContentResolver.SYNC_ERROR_AUTHENTICATION
                : r.stats.numIoExceptions > 0 ? ContentResolver.SYNC_ERROR_IO
                : r.stats.numParseExceptions > 0 ? ContentResolver.SYNC_ERROR_PARSE
                : r.stats.numConflictDetectedExceptions > 0 ? ContentResolver.SYNC_ERROR_CONFLICT
                : r.tooManyDeletions ? ContentResolver.SYNC_ERROR_TOO_MANY_DELETIONS
                : r.tooManyRetries ? ContentResolver.SYNC_ERROR_TOO_MANY_RETRIES
                : ContentResolver.SYNC_ERROR_INTERNAL;
        out.error = out.failed() ? ContentResolver.syncErrorToString(error) : null;
        return out;
    }

    // --- extras -----------------------------------------------------------------------

    /** The extras of a caller; the types Android allows, or IllegalArgumentException. */
    private static TreeMap<String, Object> extras(Bundle b) {
        TreeMap<String, Object> out = new TreeMap<>();
        if (b == null) {
            return out;
        }
        ContentResolver.validateSyncExtrasBundle(b);
        if (b.containsKey(ContentResolver.SYNC_VIRTUAL_EXTRAS_EXEMPTION_FLAG)) {
            throw new SecurityException("Invalid extras specified.");
        }
        for (String k : b.keySet()) {
            Object v = b.get(k);
            if (v instanceof Account a) {
                v = new AccountWire.Account(a.name, a.type);
            }
            if (k == null || !SyncEngine.allowedValue(v)) {
                throw new IllegalArgumentException("unexpected value type in the sync extras");
            }
            out.put(k, v);
        }
        return out;
    }

    private static Bundle bundle(Map<String, Object> extras) {
        Bundle b = new Bundle();
        for (Map.Entry<String, Object> e : extras.entrySet()) {
            String k = e.getKey();
            Object v = e.getValue();
            if (v == null) {
                b.putString(k, null);
            } else if (v instanceof Boolean x) {
                b.putBoolean(k, x);
            } else if (v instanceof Integer x) {
                b.putInt(k, x);
            } else if (v instanceof Long x) {
                b.putLong(k, x);
            } else if (v instanceof Float x) {
                b.putFloat(k, x);
            } else if (v instanceof Double x) {
                b.putDouble(k, x);
            } else if (v instanceof String x) {
                b.putString(k, x);
            } else if (v instanceof AccountWire.Account x) {
                b.putParcelable(k, new Account(x.name, x.type));
            }
        }
        return b;
    }

    // --- the calls of apps ----------------------------------------------------------------

    private static void enforce(String permission, String what) {
        if (Permissions.check(permission, Binder.getCallingUid())
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException(what + ": uid " + Binder.getCallingUid()
                    + " does not have " + permission);
        }
    }

    private static void authority(String authority) {
        if (authority == null || authority.isEmpty()) {
            throw new IllegalArgumentException("Authority must be non-empty");
        }
    }

    private static void accountAndAuthority(Account account, String authority) {
        if (account == null) {
            throw new IllegalArgumentException("Account must not be null");
        }
        authority(authority);
    }

    /** The accounts the caller sees. The engine knows them after this. */
    private Set<AccountWire.Account> mine() {
        Set<AccountWire.Account> mine = seenBy(Broker.caller(mControl, null));
        boolean known;
        synchronized (this) {
            known = mLoaded && mine.stream().allMatch(mEngine::knows);
        }
        if (!known) {
            // Added a moment ago.
            refresh();
        }
        return mine;
    }

    /** What the caller names, or null when it sees no such account. */
    private SyncEngine.Key key(Account account, String authority) {
        if (account == null) {
            throw new IllegalArgumentException("Account must not be null");
        }
        AccountWire.Account a = new AccountWire.Account(account.name, account.type);
        return mine().contains(a) ? new SyncEngine.Key(a, authority) : null;
    }

    void request(Account account, String authority, Bundle bundle) {
        TreeMap<String, Object> extras = extras(bundle);
        Set<AccountWire.Account> mine = mine();
        AccountWire.Account a = account == null ? null
                : new AccountWire.Account(account.name, account.type);
        if (a != null && !mine.contains(a)) {
            return;
        }
        synchronized (this) {
            mEngine.request(a, authority, extras, mine, now(), System.currentTimeMillis());
        }
        look();
    }

    void request(SyncRequest r) {
        if (r.isPeriodic()) {
            addPeriodic(r.getAccount(), r.getProvider(), r.getBundle(), r.getSyncRunTime(),
                    r.getSyncFlexTime());
        } else {
            request(r.getAccount(), r.getProvider(), r.getBundle());
        }
    }

    void cancel(SyncRequest r) {
        if (r.isPeriodic()) {
            enforce(WRITE_SETTINGS, "no permission to write the sync settings");
            removePeriodic(r.getAccount(), r.getProvider(), r.getBundle());
        }
        cancel(r.getAccount(), r.getProvider(), extras(r.getBundle()));
    }

    void cancel(Account account, String authority) {
        if (authority != null && authority.isEmpty()) {
            throw new IllegalArgumentException("Authority must be non-empty");
        }
        cancel(account, authority, (Map<String, Object>) null);
    }

    private void cancel(Account account, String authority, Map<String, Object> extras) {
        Collection<AccountWire.Account> mine = mine();
        synchronized (this) {
            mEngine.cancel(account == null ? null
                    : new AccountWire.Account(account.name, account.type), authority, extras,
                    mine, System.currentTimeMillis());
        }
    }

    boolean automatically(Account account, String authority) {
        enforce(READ_SETTINGS, "no permission to read the sync settings");
        SyncEngine.Key k = key(account, authority);
        synchronized (this) {
            return k != null && mEngine.automatically(k);
        }
    }

    void setAutomatically(Account account, String authority, boolean on) {
        authority(authority);
        enforce(WRITE_SETTINGS, "no permission to write the sync settings");
        SyncEngine.Key k = key(account, authority);
        if (k != null) {
            synchronized (this) {
                mEngine.setAutomatically(k, on, now(), System.currentTimeMillis());
            }
            look();
        }
    }

    int syncable(Account account, String authority) {
        enforce(READ_SETTINGS, "no permission to read the sync settings");
        SyncEngine.Key k = key(account, authority);
        synchronized (this) {
            return k != null ? mEngine.isSyncable(k) : 0;
        }
    }

    void setSyncable(Account account, String authority, int syncable) {
        authority(authority);
        enforce(WRITE_SETTINGS, "no permission to write the sync settings");
        SyncEngine.Key k = key(account, authority);
        if (k != null) {
            synchronized (this) {
                mEngine.setSyncable(k, syncable, now(), System.currentTimeMillis());
            }
            look();
        }
    }

    void addPeriodic(Account account, String authority, Bundle bundle, long periodSec,
            long flexSec) {
        accountAndAuthority(account, authority);
        enforce(WRITE_SETTINGS, "no permission to write the sync settings");
        TreeMap<String, Object> extras = extras(bundle);
        if (bundle != null && ContentResolver.invalidPeriodicExtras(bundle)) {
            throw new IllegalArgumentException("illegal extras were set");
        }
        SyncEngine.Key k = key(account, authority);
        if (k != null) {
            synchronized (this) {
                mEngine.addPeriodic(k, extras, periodSec, flexSec, now());
            }
            look();
        }
    }

    /** SyncStorageEngine.calculateDefaultFlexTime: 4% of the period, of a day at most. */
    static long defaultFlex(long periodSec) {
        return periodSec < 5 ? 0 : (long) (Math.min(periodSec, 24 * 60 * 60) * 0.04);
    }

    void removePeriodic(Account account, String authority, Bundle bundle) {
        accountAndAuthority(account, authority);
        enforce(WRITE_SETTINGS, "no permission to write the sync settings");
        TreeMap<String, Object> extras = extras(bundle);
        SyncEngine.Key k = key(account, authority);
        if (k != null) {
            synchronized (this) {
                mEngine.removePeriodic(k, extras);
            }
        }
    }

    List<PeriodicSync> periodic(Account account, String authority) {
        accountAndAuthority(account, authority);
        enforce(READ_SETTINGS, "no permission to read the sync settings");
        SyncEngine.Key k = key(account, authority);
        List<PeriodicSync> out = new ArrayList<>();
        if (k != null) {
            synchronized (this) {
                for (SyncEngine.Periodic p : mEngine.periodic(k)) {
                    out.add(new PeriodicSync(account, authority, bundle(p.extras), p.periodSec,
                            p.flexSec));
                }
            }
        }
        return out;
    }

    boolean master() {
        enforce(READ_SETTINGS, "no permission to read the sync settings");
        loaded();
        synchronized (this) {
            return mEngine.master();
        }
    }

    void setMaster(boolean on) {
        enforce(WRITE_SETTINGS, "no permission to write the sync settings");
        loaded();
        synchronized (this) {
            mEngine.setMaster(on, now(), System.currentTimeMillis());
        }
        mBroadcast.accept(new Intent(ContentResolver.ACTION_SYNC_CONN_STATUS_CHANGED));
        look();
    }

    private void loaded() {
        boolean loaded;
        synchronized (this) {
            loaded = mLoaded;
        }
        if (!loaded) {
            refresh();
        }
    }

    List<SyncInfo> current() {
        enforce(READ_STATS, "no permission to read the sync stats");
        Set<AccountWire.Account> mine = mine();
        List<SyncInfo> out = new ArrayList<>();
        synchronized (this) {
            for (SyncEngine.Run r : mEngine.running()) {
                SyncEngine.Target t = mEngine.of(r.op.key);
                int id = t != null ? t.id : 0;
                AccountWire.Account a = r.op.key.account;
                // Of another app's account: that something syncs, as on Android.
                out.add(mine.contains(a)
                        ? new SyncInfo(id, new Account(a.name, a.type), r.op.key.authority,
                                r.sinceWallMs)
                        : SyncInfo.createAccountRedacted(id, r.op.key.authority, r.sinceWallMs));
            }
        }
        return out;
    }

    SyncAdapterType[] adapterTypes() {
        loaded();
        List<SyncAdapterType> out = new ArrayList<>();
        Set<String> seen = new HashSet<>();
        for (AccountWire.SyncAdapter a : adapters()) {
            if (seen.add(a.authority + "/" + a.type)) {
                out.add(new SyncAdapterType(a.authority, a.type, a.userVisible,
                        a.supportsUploading, a.alwaysSyncable, a.allowParallel,
                        a.settingsActivity, a.packageName));
            }
        }
        return out.toArray(new SyncAdapterType[0]);
    }

    private synchronized List<AccountWire.SyncAdapter> adapters() {
        return mEngine.adapters();
    }

    boolean active(Account account, String authority) {
        enforce(READ_STATS, "no permission to read the sync stats");
        SyncEngine.Key k = key(account, authority);
        synchronized (this) {
            return k != null && mEngine.active(k.account, k.authority);
        }
    }

    boolean pending(Account account, String authority) {
        enforce(READ_STATS, "no permission to read the sync stats");
        SyncEngine.Key k = key(account, authority);
        synchronized (this) {
            return k != null && mEngine.pending(k.account, k.authority);
        }
    }

    /** Null when nothing was synced or set for it. */
    SyncStatusInfo status(Account account, String authority) {
        authority(authority);
        enforce(READ_STATS, "no permission to read the sync stats");
        SyncEngine.Key k = key(account, authority);
        synchronized (this) {
            SyncEngine.Target t = k != null ? mEngine.of(k) : null;
            if (t == null) {
                return null;
            }
            SyncEngine.Status s = t.status;
            SyncStatusInfo i = new SyncStatusInfo(t.id);
            i.lastSuccessTime = s.successMs;
            i.lastSuccessSource = s.successSource;
            i.lastFailureTime = s.failureMs;
            i.lastFailureSource = s.failureSource;
            i.lastFailureMesg = s.failure;
            i.initialFailureTime = s.firstFailureMs;
            i.pending = mEngine.pending(k.account, k.authority);
            i.totalStats.numSyncs = s.syncs;
            i.totalStats.numFailures = s.failures;
            i.totalStats.numCancels = s.cancels;
            return i;
        }
    }

    void addObserver(int mask, ISyncStatusObserver callback) {
        if (callback != null) {
            mObservers.register(callback, mask);
        }
    }

    void removeObserver(ISyncStatusObserver callback) {
        if (callback != null) {
            mObservers.unregister(callback);
        }
    }
}
