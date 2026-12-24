package org.andruna.server;

import android.app.ActivityManager;
import android.app.IServiceConnection;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.ServiceInfo;
import android.content.res.CompatibilityInfo;
import android.os.Binder;
import android.os.IBinder;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Consumer;

/**
 * The attached app processes and the services the system binds in them,
 * as ActiveServices does for a bind from the system: the app's thread
 * creates the service (scheduleCreateService) and binds it
 * (scheduleBindService); the app answers with publishService, and the
 * binder goes to the one waiting for it. Unbinding unbinds and stops the
 * service.
 *
 * <p>Apps start and bind services, their own or (when the activity
 * manager allowed it) another package's, as ActiveServices does: a
 * service is one instance however it was started or bound. A start
 * creates it once (scheduleCreateService) and delivers its intent
 * (scheduleServiceArgs) with a new start id; a bind with
 * {@code BIND_AUTO_CREATE} creates it, each distinct intent is bound once
 * (scheduleBindService) and its binder goes to every connection of that
 * intent ({@code IServiceConnection.connected}). The last connection of an
 * intent unbinds it (onUnbind; onRebind when it returned true). The
 * service is destroyed when it is neither started (stopService, stopSelf)
 * nor bound with {@code BIND_AUTO_CREATE}. A client's connections go when
 * the client's process ends.
 *
 * <p>A service whose process ended comes back when Android brings it back
 * ({@link ServiceRestart}): its connections stay, it is pending until the
 * restart's time, and its clients get the new binder. When it does not
 * come back (the process was stopped, it crashed twice in a minute, or it
 * did not start), its clients are told that the binding died.
 *
 * <p>A service whose process does not run yet is pending (ActiveServices'
 * pending services): its starts and connections are kept, and it is
 * brought up when the process attaches; the activity manager asks sysd for
 * the process.
 */
public final class AppServices {
    private static final String TAG = "AndrunaAppServices";

    /** One binding of a service by the system: its record token, the bind token, the intent. */
    public static final class Binding {
        public final IBinder token = new Binder();
        public final IBinder bindToken = new Binder();
        public final Intent intent;
        public final ProcessRecord process;
        final Consumer<IBinder> onBound;
        final Runnable onDied;

        Binding(Intent intent, ProcessRecord process, Consumer<IBinder> onBound,
                Runnable onDied) {
            this.intent = intent;
            this.process = process;
            this.onBound = onBound;
            this.onDied = onDied;
        }
    }

    /** A service an app started or bound (ServiceRecord). */
    static final class Instance {
        final IBinder token = new Binder();
        final ComponentName component;
        /** Its key: the component, and the instance bindIsolatedService names. */
        final String name;
        final ServiceInfo info;
        /** The process its manifest names. */
        final ProcessKey key;
        /** Its process; null while the process is being started (pending). */
        ProcessRecord process;
        /** The process it ran in last, while it waits for its restart. */
        ProcessRecord ended;
        boolean created;
        /** Its starts, and whether it comes back when its process ends. */
        final ServiceRestart<Start> starts = new ServiceRestart<>();
        /** The delivered starts that were granted addresses, until they end. */
        final List<Start> granted = new ArrayList<>();
        /** startForeground was called and not taken back; its notification and type. */
        boolean foreground;
        int foregroundId;
        int foregroundType;
        /**
         * It was started, or came to the foreground, while its app was in
         * use: in the foreground it may use what its type says
         * ({@link WhileInUse}). Holds until it is destroyed, as Android's
         * mAllowWhileInUsePermissionInFgs.
         */
        boolean startedInUse;
        /**
         * The startForegroundService that startForeground has to answer
         * ({@link #START_FOREGROUND_MS}); 0 for none.
         */
        long foregroundDue;
        /** When it was made, and when it was last started or bound (RunningServiceInfo). */
        final long since = SystemClock.elapsedRealtime();
        long lastActivity;
        /** The last stop when it was last started or bound ({@link PackageStops#now}). */
        long asked;
        /** The bound intents, by filter equality (IntentBindRecord). */
        final Map<Intent.FilterComparison, IntentBind> binds = new HashMap<>();

        Instance(ComponentName component, String name, ServiceInfo info, ProcessKey key,
                ProcessRecord process) {
            this.component = component;
            this.name = name;
            this.info = info;
            this.key = key;
            this.process = process;
        }

        boolean autoCreateBound() {
            for (IntentBind b : binds.values()) {
                for (Connection c : b.connections) {
                    if ((c.flags & Context.BIND_AUTO_CREATE) != 0) {
                        return true;
                    }
                }
            }
            return false;
        }

        /** How many connections it has, each counted once for all its bindings. */
        int clients() {
            Set<IBinder> conns = new HashSet<>();
            for (IntentBind b : binds.values()) {
                for (Connection c : b.connections) {
                    conns.add(c.conn.asBinder());
                }
            }
            return conns.size();
        }

        boolean wanted() {
            return starts.started() || autoCreateBound();
        }

        boolean runsIn(int uid) {
            return process != null && process.uid == uid;
        }
    }

    /**
     * One start of a service (ServiceRecord.StartItem); it owns the
     * addresses its intent grants (ADR 0196).
     */
    static final class Start {
        final Intent intent;
        final UriGrants.Needed grants;
        int id;

        Start(Intent intent, UriGrants.Needed grants) {
            this.intent = intent;
            this.grants = grants;
        }
    }

    /** One bound intent of a service and its connections (IntentBindRecord). */
    static final class IntentBind {
        final IBinder bindToken = new Binder();
        final Intent intent;
        final List<Connection> connections = new ArrayList<>();
        IBinder binder;
        boolean received;
        boolean requested;
        boolean hasBound;
        boolean doRebind;

        IntentBind(Intent intent) {
            this.intent = intent;
        }
    }

    /** One app connection to a bound intent (ConnectionRecord). */
    static final class Connection {
        final IServiceConnection conn;
        final IntentBind bind;
        final Instance instance;
        final long flags;
        /** The client: its uid, package and process, whose end unbinds it. */
        final int clientUid;
        final int clientPid;
        final String clientPackage;

        Connection(IServiceConnection conn, IntentBind bind, Instance instance, long flags,
                int clientUid, int clientPid, String clientPackage) {
            this.clientPid = clientPid;
            this.conn = conn;
            this.bind = bind;
            this.instance = instance;
            this.flags = flags;
            this.clientUid = clientUid;
            this.clientPackage = clientPackage;
        }
    }

    /** How long a service started with startForegroundService has to call startForeground. */
    static final long START_FOREGROUND_MS = 30_000;

    /** How long a restart waits before it looks again whether there is memory. */
    private static final long LOW_MEMORY_WAIT_MS = 10_000;

    /** What the services need of the activity manager. */
    interface Host {
        /** What a process runs, or who is bound to it, changed. */
        void changed();

        /** {@code component} of {@code p} did not call startForeground: its app crashes. */
        void notForeground(ProcessRecord p, ComponentName component);

        /** Windows is short of memory: what ended for it does not come back yet. */
        boolean lowMemory();

        /** The notification {@code id} of a foreground service that ended goes. */
        void cancelNotification(String packageName, int id);
    }

    /** A call to the app's thread, made outside the lock. */
    private interface Call {
        void run() throws RemoteException;
    }

    private final Packages mPackages;
    private final UriGrants mUriGrants;
    private final ProcessTable<ProcessRecord> mProcesses = new ProcessTable<>();
    private final Map<IBinder, Binding> mBindings = new HashMap<>();
    /** By {@link Instance#name}. */
    private final Map<String, Instance> mInstances = new HashMap<>();
    /** The app connections, by the connection's binder. */
    private final Map<IBinder, List<Connection>> mConnections = new HashMap<>();
    private final java.util.List<Consumer<ProcessRecord>> mAttachListeners =
            new java.util.ArrayList<>();
    private long mBindSeq;
    private long mForegroundSeq;
    private volatile Host mHost = new Host() {
        @Override
        public void changed() {}

        @Override
        public void notForeground(ProcessRecord p, ComponentName component) {}

        @Override
        public boolean lowMemory() {
            return false;
        }

        @Override
        public void cancelNotification(String packageName, int id) {}
    };
    /** The services whose onDestroy did not return yet. Locked. */
    private final ServiceStops mStops = new ServiceStops();
    private final ServiceRestart.Crashes mCrashes = new ServiceRestart.Crashes();
    /** Ended processes of which sysd has not said why they ended. */
    private final List<ProcessRecord> mUnexplained = new ArrayList<>();
    private static final int MAX_UNEXPLAINED = 16;
    /** Has a process started for its pending services. */
    private volatile java.util.function.BiConsumer<ProcessKey, Long> mStarter =
            (key, asked) -> {};
    private volatile PackageStops mPackageStops = new PackageStops();
    private final java.util.concurrent.ScheduledExecutorService mRestarts =
            java.util.concurrent.Executors.newSingleThreadScheduledExecutor(r -> {
                Thread t = new Thread(r, "service-restarts");
                t.setDaemon(true);
                return t;
            });

    public AppServices(Packages packages, UriGrants uriGrants) {
        mPackages = packages;
        mUriGrants = uriGrants;
    }

    /**
     * {@code starter} asks for a process when it does not run, for something
     * that was asked for at that number of {@code stops}.
     */
    void setProcessStarter(java.util.function.BiConsumer<ProcessKey, Long> starter,
            PackageStops stops) {
        mStarter = starter;
        mPackageStops = stops;
    }

    void setHost(Host host) {
        mHost = host;
    }

    /** {@code listener} hears of each process that attaches. */
    public synchronized void addAttachListener(Consumer<ProcessRecord> listener) {
        mAttachListeners.add(listener);
    }

    /**
     * An app process attached (ActivityManagerService.attachApplication,
     * after bindApplication): the services that wait for it are brought up.
     */
    public void attached(ProcessRecord p) {
        java.util.List<Consumer<ProcessRecord>> listeners;
        List<Call> calls = new ArrayList<>();
        ProcessRecord old;
        synchronized (this) {
            old = mProcesses.get(p.key);
        }
        if (old != null) {
            // Its binder's death was not told yet.
            died(old);
        }
        synchronized (this) {
            if (mPackageStops.fromStopped(p.pid)) {
                // It ends: what is asked for since waits for the next one.
                return;
            }
            mProcesses.put(p);
            listeners = new java.util.ArrayList<>(mAttachListeners);
            for (Instance inst : mInstances.values()) {
                if (inst.process == null && inst.key.equals(p.key)) {
                    inst.process = p;
                    if (inst.wanted()) {
                        // Also one whose restart was due later, as Android.
                        bringUp(inst, calls);
                    }
                }
            }
        }
        try {
            p.thread.asBinder().linkToDeath(() -> died(p), 0);
        } catch (RemoteException e) {
            died(p);
            return;
        }
        call(null, calls);
        for (Consumer<ProcessRecord> l : listeners) {
            l.accept(p);
        }
    }

    private void died(ProcessRecord p) {
        List<Call> calls = new ArrayList<>();
        List<Runnable> bindings = new ArrayList<>();
        synchronized (this) {
            if (p.dead) {
                return;
            }
            p.dead = true;
            mProcesses.remove(p);
            mStops.ended(p.pid);
            mBindings.values().removeIf(b -> {
                if (b.process == p && b.onDied != null) {
                    bindings.add(b.onDied);
                }
                return b.process == p;
            });
            // Its connections go first, as when Android's client process
            // dies: they bring back no service, of its own or another's.
            List<IBinder> gone = new ArrayList<>();
            for (Map.Entry<IBinder, List<Connection>> e : mConnections.entrySet()) {
                Connection c = e.getValue().get(0);
                if (c.clientUid == p.uid && c.clientPid == p.pid) {
                    gone.add(e.getKey());
                }
            }
            for (IBinder b : gone) {
                unbindLocked(mConnections.remove(b), p, calls);
            }
            ServiceRestart.Cause cause = p.cause == null ? ServiceRestart.Cause.ENDED
                    : causeOf(p, p.cause);
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (inst.process == p) {
                    restartLocked(inst, p, cause, calls);
                }
            }
            if (p.cause == null) {
                mUnexplained.add(p);
                if (mUnexplained.size() > MAX_UNEXPLAINED) {
                    mUnexplained.remove(0);
                }
            }
        }
        call(null, calls);
        bindings.forEach(Runnable::run);
    }

    /**
     * Whether the jobs that ran in {@code p}, which ended, run again, as far
     * as sysd said why it ended by now.
     */
    synchronized boolean jobsGoOn(ProcessRecord p) {
        return p.cause == null || ServiceRestart.jobsGoOn(p.cause);
    }

    /** What sysd's {@code word} means for the services of {@code p}; counts crashes. Locked. */
    private ServiceRestart.Cause causeOf(ProcessRecord p, String word) {
        ServiceRestart.Cause c = ServiceRestart.Cause.of(word);
        if (c == ServiceRestart.Cause.CRASHED
                && mCrashes.again(p.key.toString(), SystemClock.uptimeMillis())) {
            Slog.w(TAG, p.processName + " crashed twice in a minute: its services stay down");
            return ServiceRestart.Cause.STOPPED;
        }
        return c;
    }

    /**
     * {@code inst}'s process {@code p} ended for {@code cause}: it is
     * pending until its restart, or dropped. Locked.
     */
    private void restartLocked(Instance inst, ProcessRecord p, ServiceRestart.Cause cause,
            List<Call> calls) {
        inst.process = null;
        endForeground(inst, calls);
        inst.foregroundDue = 0;
        if (!inst.created) {
            // Nothing ran: its connections wait for someone to create it.
            return;
        }
        inst.created = false;
        // They ended with the process; a start delivered again gets its own.
        endGrants(inst, Integer.MAX_VALUE);
        for (IntentBind b : inst.binds.values()) {
            b.binder = null;
            b.received = false;
            b.requested = false;
            b.hasBound = false;
            b.doRebind = false;
        }
        long delay = inst.starts.died(cause, inst.autoCreateBound(), SystemClock.uptimeMillis());
        if (delay == ServiceRestart.NEVER) {
            dropLocked(inst, calls);
            return;
        }
        inst.ended = p;
        Slog.i(TAG, inst.component.flattenToShortString() + " comes back in " + delay + " ms");
        mRestarts.schedule(() -> restart(inst, p), delay,
                java.util.concurrent.TimeUnit.MILLISECONDS);
    }

    /** {@code inst}'s restart after the end of {@code p} is due. */
    private void restart(Instance inst, ProcessRecord p) {
        long asked;
        synchronized (this) {
            asked = inst.asked;
            if (mInstances.get(inst.name) != inst || inst.process != null
                    || inst.ended != p) {
                return;
            }
        }
        if (mHost.lowMemory()) {
            mRestarts.schedule(() -> restart(inst, p), LOW_MEMORY_WAIT_MS,
                    java.util.concurrent.TimeUnit.MILLISECONDS);
            return;
        }
        mStarter.accept(inst.key, asked);
    }

    /**
     * sysd's {@code process-exit}: {@code run} ended for {@code word}. It
     * comes before or after the process's binder dies.
     */
    void exited(ProcessRun run, String word) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            ProcessRecord p = mProcesses.run(run.key, run.pid);
            if (p != null) {
                if (p.cause == null) {
                    p.cause = word;
                }
                return;
            }
            p = null;
            for (ProcessRecord u : mUnexplained) {
                if (u.pid == run.pid && u.key.equals(run.key)) {
                    p = u;
                }
            }
            if (p == null) {
                return;
            }
            mUnexplained.remove(p);
            p.cause = word;
            ServiceRestart.Cause cause = causeOf(p, word);
            if (cause == ServiceRestart.Cause.ENDED || cause == ServiceRestart.Cause.CRASHED) {
                return;
            }
            // Someone ended it: what waits for a restart does not come back.
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (inst.ended == p && inst.process == null
                        && (cause == ServiceRestart.Cause.STOPPED || !inst.autoCreateBound())) {
                    inst.starts.stop();
                    dropLocked(inst, calls);
                }
            }
        }
        call(null, calls);
    }

    /**
     * sysd stops {@code packageName} for {@code word}: its processes count
     * as ended for its services, and those that wait for a process or for
     * their restart go, as in Android's force stop.
     */
    void packageStopped(String packageName, String word) {
        List<ProcessRecord> procs;
        synchronized (this) {
            procs = mProcesses.of(packageName);
            procs.removeIf(p -> !mPackageStops.fromStopped(p.pid));
            for (ProcessRecord p : procs) {
                if (p.cause == null) {
                    p.cause = word;
                }
            }
        }
        procs.forEach(this::died);
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (inst.process == null && inst.key.packageName.equals(packageName)
                        && mPackageStops.since(packageName, inst.asked)) {
                    inst.starts.stop();
                    dropLocked(inst, calls);
                }
            }
        }
        if (!calls.isEmpty()) {
            call(null, calls);
        }
    }

    /**
     * {@code inst}, which does not run, goes: its connections learn that
     * the binding died ({@code onBindingDied}). Locked.
     */
    private void dropLocked(Instance inst, List<Call> calls) {
        mInstances.remove(inst.name, inst);
        for (IntentBind b : inst.binds.values()) {
            for (Connection c : b.connections) {
                forgetConnection(c);
                calls.add(() -> c.conn.connected(inst.component, null, null, true /* dead */));
            }
            b.connections.clear();
        }
    }

    /** Takes {@code c} out of the connections of its client. Locked. */
    private void forgetConnection(Connection c) {
        List<Connection> l = mConnections.get(c.conn.asBinder());
        if (l != null) {
            l.remove(c);
            if (l.isEmpty()) {
                mConnections.remove(c.conn.asBinder());
            }
        }
    }

    /** The running process {@code key}, or null. */
    synchronized ProcessRecord process(ProcessKey key) {
        return mProcesses.get(key);
    }

    /**
     * Binds {@code component} in its running process; {@code onBound} gets
     * the service's binder (or null when its onBind returned none),
     * {@code onDied} runs when the process ends before {@link #unbind}. Null
     * when the process does not run or the service does not exist.
     */
    public Binding bind(ComponentName component, Intent intent, Consumer<IBinder> onBound,
            Runnable onDied) throws RemoteException {
        ServiceInfo info = mPackages.serviceInfo(component, 0);
        ProcessKey key = info != null ? mPackages.process(info) : null;
        ProcessRecord p = key != null && mayRunIn(info, key) ? process(key) : null;
        if (p == null) {
            return null;
        }
        Binding b = new Binding(new Intent(intent).setComponent(component), p, onBound, onDied);
        long seq;
        synchronized (this) {
            if (p.dead) {
                return null;
            }
            mBindings.put(b.token, b);
            seq = ++mBindSeq;
        }
        mHost.changed();
        long ident = Binder.clearCallingIdentity();
        try {
            p.thread.scheduleCreateService(b.token, info,
                    CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO,
                    ActivityManager.PROCESS_STATE_SERVICE);
            p.thread.scheduleBindService(b.token, b.bindToken, b.intent, false /* rebind */,
                    ActivityManager.PROCESS_STATE_SERVICE, seq);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return b;
    }

    /** Unbinds and stops the service of {@code b}. */
    public void unbind(Binding b) {
        synchronized (this) {
            if (mBindings.remove(b.token) == null) {
                return;
            }
        }
        mHost.changed();
        long ident = Binder.clearCallingIdentity();
        try {
            b.process.thread.scheduleUnbindService(b.token, b.bindToken, b.intent);
            b.process.thread.scheduleStopService(b.token);
        } catch (RemoteException e) {
            Slog.w(TAG, "the process of " + b.intent.getComponent() + " is gone", e);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    // --- services apps start and bind ----------------------------------------------

    /**
     * The instance of {@code component}, or the one {@code instance} names,
     * made when there is none: in its process {@code key}, or pending when
     * that does not run. Locked.
     */
    private Instance instanceFor(ComponentName component, String instance, ServiceInfo info,
            ProcessKey key) {
        String name = ServiceNames.record(component.flattenToString(), instance);
        Instance inst = mInstances.get(name);
        ProcessRecord p = mProcesses.get(key);
        // The process changes with an update of the package only.
        if (inst == null || !inst.key.equals(key)
                || (inst.process != null && inst.process != p)) {
            inst = new Instance(component, name, info, key, p);
            mInstances.put(name, inst);
        }
        inst.lastActivity = SystemClock.uptimeMillis();
        return inst;
    }

    /** Whether the service {@code info} gets the process {@code key}: an isolated one its own. */
    private boolean mayRunIn(ServiceInfo info, ProcessKey key) {
        if (!Packages.isolated(info) || mPackages.isIsolated(key)) {
            return true;
        }
        Slog.w(TAG, "the isolated service " + info.name + " is not started: another component"
                + " of its package runs in " + key);
        return false;
    }

    /** The instance of {@code component} that is started, or null. Locked. */
    private Instance instance(ComponentName component) {
        return mInstances.get(component.flattenToString());
    }

    /** The caller's own service {@code token}, or null. Locked. */
    private Instance own(ComponentName component, IBinder token) {
        for (Instance inst : mInstances.values()) {
            if (inst.token == token && inst.component.equals(component)
                    && inst.runsIn(Binder.getCallingUid())) {
                return inst;
            }
        }
        return null;
    }

    /** Runs the calls on the app's thread as the system, in order. */
    private void call(ComponentName component, List<Call> calls) {
        mHost.changed();
        if (calls.isEmpty()) {
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            for (Call c : calls) {
                try {
                    c.run();
                } catch (RemoteException e) {
                    Slog.w(TAG, "the process of "
                            + (component != null ? component : "a client or service")
                            + " is gone", e);
                }
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Creates {@code inst} when it is not created yet, binds each of its
     * intents that has connections and is not bound
     * (requestServiceBindingsLocked), then delivers the starts that wait.
     * Locked; the calls go to {@code out}. Nothing while it is pending.
     */
    private void bringUp(Instance inst, List<Call> out) {
        ProcessRecord p = inst.process;
        if (p == null) {
            return;
        }
        if (!inst.created) {
            inst.created = true;
            if (inst.ended != null) {
                inst.ended = null;
                inst.starts.restarted(SystemClock.uptimeMillis());
            }
            out.add(() -> p.thread.scheduleCreateService(inst.token, inst.info,
                    CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO,
                    ActivityManager.PROCESS_STATE_SERVICE));
        }
        for (IntentBind b : inst.binds.values()) {
            requestBind(inst, b, false, out);
        }
        deliverStarts(inst, out);
    }

    /** Delivers the starts that wait (scheduleServiceArgs), with their grants. Locked. */
    private void deliverStarts(Instance inst, List<Call> out) {
        ProcessRecord p = inst.process;
        for (ServiceRestart.Start<Start> s : inst.starts.deliver()) {
            int flags = s.flags();
            Start args = s.intent;
            if (args != null && args.grants != null) {
                args.id = s.id;
                inst.granted.add(args);
                mUriGrants.give(args.grants, args, p.pid);
            }
            Intent intent = args != null ? args.intent : null;
            out.add(() -> p.thread.scheduleServiceArgs(inst.token,
                    new android.content.pm.ParceledListSlice<>(java.util.List.of(
                            new android.app.ServiceStartArgs(false, s.id, flags, intent)))));
        }
    }

    /**
     * The app's serviceDoneExecuting for {@code onStartCommand}: the start
     * {@code startId} of the caller's service {@code token} returned
     * {@code result}.
     */
    synchronized void startDone(IBinder token, int startId, int result) {
        for (Instance inst : mInstances.values()) {
            if (inst.token == token && inst.runsIn(Binder.getCallingUid())) {
                inst.starts.done(startId, result);
                return;
            }
        }
    }

    /** The starts of {@code inst} up to {@code startId} are done. Locked. */
    private void endGrants(Instance inst, int startId) {
        inst.granted.removeIf(s -> {
            if (s.id > startId) {
                return false;
            }
            mUriGrants.end(s);
            return true;
        });
    }

    /** Asks the service to bind {@code b} (requestServiceBindingLocked). Locked. */
    private void requestBind(Instance inst, IntentBind b, boolean rebind, List<Call> out) {
        ProcessRecord p = inst.process;
        if (p == null || !inst.created || b.connections.isEmpty() || (b.requested && !rebind)) {
            return;
        }
        long seq = ++mBindSeq;
        out.add(() -> p.thread.scheduleBindService(inst.token, b.bindToken, b.intent, rebind,
                ActivityManager.PROCESS_STATE_SERVICE, seq));
        if (!rebind) {
            b.requested = true;
        }
        b.hasBound = true;
        b.doRebind = false;
    }

    /** {@code inst} is not in the foreground any more: its notification goes. Locked. */
    private void endForeground(Instance inst, List<Call> out) {
        if (!inst.foreground) {
            return;
        }
        int id = inst.foregroundId;
        inst.foreground = false;
        inst.foregroundId = 0;
        inst.foregroundType = 0;
        if (id != 0) {
            out.add(() -> mHost.cancelNotification(inst.component.getPackageName(), id));
        }
    }

    /**
     * Service.startForeground with the notification {@code id} and
     * {@code type} for the caller's service {@code token}.
     */
    void setForeground(ComponentName component, IBinder token, int id, int type) {
        synchronized (this) {
            Instance inst = own(component, token);
            if (inst == null) {
                return;
            }
            inst.foreground = true;
            inst.foregroundId = id;
            inst.foregroundType = type;
            inst.foregroundDue = 0;
        }
        mHost.changed();
    }

    /**
     * Service.stopForeground: the id of the notification that stays (with
     * {@code detach}) or goes, 0 when the service was not in the
     * foreground.
     */
    int stopForeground(ComponentName component, IBinder token) {
        int id;
        synchronized (this) {
            Instance inst = own(component, token);
            if (inst == null || !inst.foreground) {
                return 0;
            }
            id = inst.foregroundId;
            inst.foreground = false;
            inst.foregroundId = 0;
            inst.foregroundType = 0;
        }
        mHost.changed();
        return id;
    }

    /** The type {@code token}'s service is in the foreground with, or 0. */
    synchronized int foregroundType(ComponentName component, IBinder token) {
        Instance inst = own(component, token);
        return inst != null ? inst.foregroundType : 0;
    }

    /** Whether {@code component} is started and not stopped since. */
    synchronized boolean started(ComponentName component) {
        Instance inst = instance(component);
        return inst != null && inst.starts.started();
    }

    /**
     * Whether the caller's service {@code token} was started while its app
     * was in use; {@code now} says that the app is.
     */
    synchronized boolean startedInUse(ComponentName component, IBinder token, boolean now) {
        Instance inst = own(component, token);
        if (inst == null) {
            return false;
        }
        inst.startedInUse |= now;
        return inst.startedInUse;
    }

    /** {@code component} was started with startForegroundService. Locked. */
    private void expectForeground(Instance inst) {
        if (inst.foreground || inst.foregroundDue != 0) {
            return;
        }
        long due = ++mForegroundSeq;
        inst.foregroundDue = due;
        mRestarts.schedule(() -> {
            ProcessRecord p;
            synchronized (this) {
                if (inst.foregroundDue != due) {
                    return;
                }
                inst.foregroundDue = 0;
                p = inst.process;
            }
            if (p != null) {
                mHost.notForeground(p, inst.component);
            }
        }, START_FOREGROUND_MS, java.util.concurrent.TimeUnit.MILLISECONDS);
    }

    /**
     * The app is idle: the started services in its process {@code pid} that
     * are not in the foreground stop, as Android's
     * stopInBackgroundLocked; those someone is bound to go on for them.
     */
    void stopInBackground(int pid) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (inst.process != null && inst.process.pid == pid && inst.starts.started()
                        && !inst.foreground && inst.foregroundDue == 0) {
                    Slog.i(TAG, "stopping " + inst.component.flattenToShortString()
                            + ": its app is in the background");
                    inst.starts.stop();
                    bringDownIfNeeded(inst, calls);
                }
            }
        }
        call(null, calls);
    }

    /**
     * A task of {@code packageName} was removed (ActiveServices.cleanUpServices):
     * each of its started services that runs hears onTaskRemoved with
     * {@code baseIntent}, the intent of the task's root, as a start that
     * says the task was removed and counts as no new start; those declared
     * {@code android:stopWithTask} stop instead. Bound services are not
     * told, as on Android.
     */
    void taskRemoved(String packageName, Intent baseIntent) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (!inst.component.getPackageName().equals(packageName)
                        || !inst.starts.started()) {
                    continue;
                }
                if ((inst.info.flags & ServiceInfo.FLAG_STOP_WITH_TASK) != 0) {
                    Slog.i(TAG, "stopping " + inst.component.flattenToShortString()
                            + ": its task was removed and it stops with it");
                    inst.starts.stop();
                    bringDownIfNeeded(inst, calls);
                    continue;
                }
                ProcessRecord p = inst.process;
                if (p == null || !inst.created) {
                    // Not running: there is no instance to tell.
                    continue;
                }
                int id = inst.starts.lastId();
                calls.add(() -> p.thread.scheduleServiceArgs(inst.token,
                        new android.content.pm.ParceledListSlice<>(java.util.List.of(
                                new android.app.ServiceStartArgs(true /* taskRemoved */, id,
                                        0, baseIntent)))));
            }
        }
        call(null, calls);
    }

    private static int targetSdk(ServiceInfo info) {
        return info.applicationInfo != null ? info.applicationInfo.targetSdkVersion
                : Integer.MAX_VALUE;
    }

    /**
     * The services that run in the processes of {@code uid}, at most
     * {@code max}, as Android describes them to an app without
     * REAL_GET_TASKS. Crashes of a service are not counted here.
     */
    synchronized List<ActivityManager.RunningServiceInfo> running(int uid, int max) {
        List<ActivityManager.RunningServiceInfo> out = new ArrayList<>();
        for (Instance inst : mInstances.values()) {
            if (out.size() >= max) {
                break;
            }
            if (inst.process == null || inst.process.uid != uid) {
                continue;
            }
            ActivityManager.RunningServiceInfo i = new ActivityManager.RunningServiceInfo();
            i.service = inst.component;
            i.pid = inst.process.pid;
            i.uid = uid;
            i.process = inst.process.processName;
            i.foreground = inst.foreground;
            i.activeSince = inst.since;
            i.started = inst.starts.started();
            i.clientCount = inst.clients();
            i.lastActivityTime = inst.lastActivity;
            i.flags = (i.foreground ? ActivityManager.RunningServiceInfo.FLAG_FOREGROUND : 0)
                    | (i.started ? ActivityManager.RunningServiceInfo.FLAG_STARTED : 0);
            out.add(i);
        }
        return out;
    }

    /**
     * The process that made {@code c}, of those that run ({@code pids}); all
     * of its app when it is not known which.
     */
    private List<ProcessRecord> clientsOf(Connection c, java.util.Set<Integer> pids) {
        List<ProcessRecord> out = new ArrayList<>();
        for (int pid : c.clientPid != 0 ? java.util.Set.of(c.clientPid) : pids) {
            ProcessRecord p = mProcesses.byPid(pid);
            if (p != null && p.uid == c.clientUid) {
                out.add(p);
            }
        }
        return out;
    }

    /** What the services say about the processes {@code facts}, by pid. */
    synchronized void addFacts(Map<Integer, ProcessRanking.Facts> facts) {
        for (Instance inst : mInstances.values()) {
            ProcessRanking.Facts f = inst.process != null ? facts.get(inst.process.pid) : null;
            if (f == null) {
                continue;
            }
            f.over = false;
            if (!inst.created) {
                continue;
            }
            f.service |= inst.starts.started();
            // Also while startForeground is awaited, as Android.
            f.foregroundService |= inst.foreground || inst.foregroundDue != 0;
            if (inst.foreground && inst.startedInUse) {
                f.serviceUses |= WhileInUse.ofService(inst.foregroundType, targetSdk(inst.info));
            }
            for (IntentBind b : inst.binds.values()) {
                for (Connection c : b.connections) {
                    for (ProcessRecord client : clientsOf(c, facts.keySet())) {
                        // Up to API 29 a client passes on what it may use
                        // without asking for it.
                        ApplicationInfo ai = mPackages.applicationInfo(c.clientPackage, 0);
                        f.clients.add(new ProcessRanking.Client(client.pid,
                                (c.flags & Context.BIND_WAIVE_PRIORITY) != 0,
                                (c.flags & Context.BIND_INCLUDE_CAPABILITIES) != 0
                                        || (ai != null && ai.targetSdkVersion
                                                < android.os.Build.VERSION_CODES.R)));
                    }
                }
            }
        }
        for (int pid : mStops.pids(SystemClock.uptimeMillis())) {
            ProcessRanking.Facts f = facts.get(pid);
            if (f != null) {
                f.over = false;
                f.service = true;
            }
        }
        // The system's own bindings: a job runs.
        for (Binding b : mBindings.values()) {
            ProcessRanking.Facts f = facts.get(b.process.pid);
            if (f != null) {
                f.over = false;
                f.working = true;
            }
        }
    }

    /**
     * Destroys {@code inst} when it is neither started nor bound with
     * BIND_AUTO_CREATE (bringDownServiceIfNeededLocked): its other
     * connections learn the binding died, its bound intents are unbound and
     * the service is stopped. Locked.
     */
    private void bringDownIfNeeded(Instance inst, List<Call> out) {
        if (inst.wanted() || mInstances.get(inst.name) != inst) {
            return;
        }
        mInstances.remove(inst.name);
        endGrants(inst, Integer.MAX_VALUE);
        ProcessRecord p = inst.process;
        if (inst.foregroundDue != 0 && inst.created) {
            // As Android: stopping it does not take back what was promised.
            out.add(() -> mHost.notForeground(p, inst.component));
        }
        inst.foregroundDue = 0;
        endForeground(inst, out);
        for (IntentBind b : inst.binds.values()) {
            for (Connection c : b.connections) {
                forgetConnection(c);
                if (inst.created) {
                    out.add(() -> c.conn.connected(inst.component, null, null, true /* dead */));
                }
            }
            if (inst.created && b.hasBound) {
                out.add(() -> p.thread.scheduleUnbindService(inst.token, b.bindToken,
                        b.intent));
            }
        }
        if (inst.created) {
            mStops.begin(inst.token, p.pid, p.uid, SystemClock.uptimeMillis());
            // Its process is looked at again when it does not answer.
            mRestarts.schedule(() -> mHost.changed(), ServiceStops.LIMIT_MS + 100,
                    java.util.concurrent.TimeUnit.MILLISECONDS);
            out.add(() -> p.thread.scheduleStopService(inst.token));
        }
    }

    /** The app's serviceDoneExecuting for {@code onDestroy} of its service {@code token}. */
    void stopDone(IBinder token) {
        synchronized (this) {
            if (!mStops.done(token, Binder.getCallingUid())) {
                return;
            }
        }
        mHost.changed();
    }

    /**
     * Starts {@code component} (an app's startService, the activity manager
     * having checked the caller may), creating it on its first start; in
     * the process its manifest names, or pending until that attaches. The
     * component, or null when there is no such service.
     * {@code grants} are the addresses the start's intent gives it;
     * {@code foreground}: startForeground has to follow; {@code inUse}: the
     * start came from an app that is in use; {@code asked}: the last stop
     * before it ({@link PackageStops#now}). Null too when its app was
     * stopped since.
     */
    ComponentName start(ComponentName component, Intent intent, UriGrants.Needed grants,
            boolean foreground, boolean inUse, long asked) {
        ServiceInfo info = mPackages.serviceInfo(component, 0);
        if (info == null) {
            return null;
        }
        List<Call> calls = new ArrayList<>();
        Start args = new Start(new Intent(intent).setComponent(component), grants);
        ProcessKey key = mPackages.process(info);
        if (!mayRunIn(info, key)) {
            return null;
        }
        // What a stop just before it ends takes no part of this start along.
        packageStopped(key.packageName, "stopped");
        synchronized (this) {
            if (mPackageStops.since(key.packageName, asked)) {
                return null;
            }
            Instance inst = instanceFor(component, null, info, key);
            inst.asked = Math.max(inst.asked, asked);
            inst.starts.start(args);
            inst.startedInUse |= inUse;
            if (foreground) {
                expectForeground(inst);
            }
            bringUp(inst, calls);
        }
        call(component, calls);
        return component;
    }

    /** Stops the started {@code component} (the caller was checked): 1 when it ran. */
    public int stop(ComponentName component) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            Instance inst = instance(component);
            if (inst == null || !inst.starts.stop()) {
                return 0;
            }
            bringDownIfNeeded(inst, calls);
        }
        call(component, calls);
        return 1;
    }

    /**
     * A service's stopSelf: stops it when {@code token} is its record and
     * {@code startId} is negative or its last start id.
     */
    public boolean stopToken(ComponentName component, IBinder token, int startId) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            Instance inst = own(component, token);
            if (inst == null || !inst.starts.started()) {
                return false;
            }
            // Done with the starts up to this one, also when a later one
            // keeps the service.
            endGrants(inst, startId < 0 ? Integer.MAX_VALUE : startId);
            if (!inst.starts.stopSelf(startId)) {
                return false;
            }
            bringDownIfNeeded(inst, calls);
        }
        call(component, calls);
        return true;
    }

    /** The manifest's entry of the caller's service {@code token}, or null. */
    synchronized ServiceInfo infoOf(ComponentName component, IBinder token) {
        Instance inst = own(component, token);
        return inst != null ? inst.info : null;
    }

    /**
     * Binds {@code component} for {@code conn} of the process
     * {@code clientPid} of {@code clientPackage} (0: not known which of its
     * processes; the caller then unbinds when that one ends)
     * (an app's bindService, the activity manager having checked the
     * caller may): 1 when the binding is made (the connection gets the
     * binder when the service publishes it, after its process attaches
     * when it is pending), 0 when there is no such enabled service.
     */
    public int bindApp(ComponentName component, Intent intent, IServiceConnection conn,
            long flags, int clientUid, int clientPid, String clientPackage, long asked) {
        return bindApp(component, null, intent, conn, flags, clientUid, clientPid,
                clientPackage, asked);
    }

    /** {@link #bindApp} of the {@code instance} of an isolated service, or null for its first. */
    int bindApp(ComponentName component, String instance, Intent intent,
            IServiceConnection conn, long flags, int clientUid, int clientPid,
            String clientPackage, long asked) {
        ServiceInfo info = mPackages.serviceInfo(component, 0);
        if (info == null) {
            return 0;
        }
        List<Call> calls = new ArrayList<>();
        ProcessKey key = mPackages.process(info, instance);
        if (!mayRunIn(info, key)) {
            return 0;
        }
        packageStopped(key.packageName, "stopped");
        synchronized (this) {
            if (mPackageStops.since(key.packageName, asked)) {
                return 0;
            }
            Instance inst = instanceFor(component, instance, info, key);
            inst.asked = Math.max(inst.asked, asked);
            Intent bound = new Intent(intent).setComponent(component);
            IntentBind b = inst.binds.computeIfAbsent(new Intent.FilterComparison(bound),
                    k -> new IntentBind(bound));
            Connection c = new Connection(conn, b, inst, flags, clientUid, clientPid,
                    clientPackage);
            b.connections.add(c);
            mConnections.computeIfAbsent(conn.asBinder(), k -> new ArrayList<>()).add(c);
            if ((flags & Context.BIND_AUTO_CREATE) != 0) {
                bringUp(inst, calls);
            }
            if (inst.created && b.received) {
                // Bound before: the binder the service published goes to the
                // new connection; onRebind when onUnbind asked for it.
                IBinder binder = b.binder;
                calls.add(() -> conn.connected(component, binder, null, false));
                if (b.connections.size() == 1 && b.doRebind) {
                    requestBind(inst, b, true, calls);
                }
            } else {
                requestBind(inst, b, false, calls);
            }
        }
        call(component, calls);
        return 1;
    }

    /**
     * An app's unbindService: the connection's bindings go; an intent
     * without connections is unbound and a service nothing keeps is
     * destroyed. False when {@code conn} has no binding of the caller.
     */
    public boolean unbindApp(IServiceConnection conn, int callerUid) {
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            List<Connection> l = mConnections.get(conn.asBinder());
            if (l == null || l.isEmpty() || l.get(0).clientUid != callerUid) {
                return false;
            }
            mConnections.remove(conn.asBinder());
            unbindLocked(l, null, calls);
        }
        call(null, calls);
        return true;
    }

    /**
     * Removes the connections {@code l} (of one binder); {@code dead} is
     * the process that ended (or null), whose services get no call and are
     * looked after by {@link #died}. Locked.
     */
    private void unbindLocked(List<Connection> l, ProcessRecord dead, List<Call> calls) {
        if (l == null) {
            return;
        }
        for (Connection c : l) {
            Instance inst = c.instance;
            IntentBind b = c.bind;
            b.connections.remove(c);
            if (dead != null && inst.process == dead) {
                continue;
            }
            if (b.connections.isEmpty() && b.hasBound && inst.created) {
                b.hasBound = false;
                b.doRebind = false;
                ProcessRecord p = inst.process;
                calls.add(() -> p.thread.scheduleUnbindService(inst.token, b.bindToken,
                        b.intent));
            }
            if ((c.flags & Context.BIND_AUTO_CREATE) != 0) {
                bringDownIfNeeded(inst, calls);
            } else if (!inst.created && !inst.starts.started() && !hasConnections(inst)
                    && mInstances.get(inst.name) == inst) {
                // Never created, and nothing waits for it any more.
                mInstances.remove(inst.name);
            }
        }
    }

    private static boolean hasConnections(Instance inst) {
        for (IntentBind b : inst.binds.values()) {
            if (!b.connections.isEmpty()) {
                return true;
            }
        }
        return false;
    }

    /**
     * The process {@code key} did not start: its pending services go, and
     * their clients are told. As Android drops a service whose process
     * cannot be started. Not those {@code asked} for later.
     */
    int dropPending(ProcessKey key, long asked) {
        int n = 0;
        List<Call> calls = new ArrayList<>();
        synchronized (this) {
            for (Instance inst : new ArrayList<>(mInstances.values())) {
                if (inst.process == null && inst.key.equals(key) && inst.asked <= asked) {
                    dropLocked(inst, calls);
                    n++;
                }
            }
        }
        call(null, calls);
        return n;
    }

    /** The app's unbindFinished: onUnbind returned true, so a later bind calls onRebind. */
    public synchronized void unbindFinished(IBinder token, IBinder bindToken) {
        for (Instance inst : mInstances.values()) {
            if (inst.token != token || !inst.runsIn(Binder.getCallingUid())) {
                continue;
            }
            for (IntentBind b : inst.binds.values()) {
                if (b.bindToken == bindToken && b.connections.isEmpty()) {
                    b.doRebind = true;
                }
            }
        }
    }

    /** The app's publishService: the service's binder for a binding. */
    void published(IBinder token, IBinder bindToken, IBinder service) {
        Binding b;
        List<Call> calls = new ArrayList<>();
        ComponentName component = null;
        synchronized (this) {
            b = mBindings.get(token);
            if (b == null) {
                for (Instance inst : mInstances.values()) {
                    if (inst.token != token || !inst.runsIn(Binder.getCallingUid())) {
                        continue;
                    }
                    for (IntentBind ib : inst.binds.values()) {
                        if (ib.bindToken != bindToken) {
                            continue;
                        }
                        ib.binder = service;
                        ib.received = true;
                        component = inst.component;
                        for (Connection c : ib.connections) {
                            final ComponentName cn = inst.component;
                            calls.add(() -> c.conn.connected(cn, service, null, false));
                        }
                    }
                }
            }
        }
        if (b == null) {
            if (component == null) {
                Slog.w(TAG, "publishService for an unknown binding");
                return;
            }
            call(component, calls);
            return;
        }
        if (b.bindToken != bindToken || b.process.uid != Binder.getCallingUid()) {
            Slog.w(TAG, "publishService for an unknown binding");
            return;
        }
        b.onBound.accept(service);
    }
}
