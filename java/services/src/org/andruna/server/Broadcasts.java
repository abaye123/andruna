package org.andruna.server;

import android.app.ActivityManager;
import android.app.BroadcastOptions;
import android.content.ComponentName;
import android.content.Context;
import android.content.IIntentReceiver;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.PackageParser;
import android.content.res.CompatibilityInfo;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import java.io.File;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;

/**
 * The activity manager's broadcasts (ADR 0104): receivers apps register at
 * run time, and broadcasts delivered to them and to manifest receivers.
 *
 * <ul>
 *   <li>Runtime receivers (registerReceiver) get a broadcast whose intent
 *       matches one of their filters, honoring the receiver's required
 *       permission (the sender must hold it), the sender's required
 *       permissions (the receiver must hold them), RECEIVER_NOT_EXPORTED
 *       (only the same uid or the system) and an intent limited to a
 *       package.</li>
 *   <li>Manifest receivers get a broadcast that names their package or
 *       component, and an implicit one by Android's rules
 *       ({@link BroadcastRules#implicitReachesManifest}: a running process
 *       gets it; one that does not run only for its exceptions, the
 *       include-background flag, or an app targeting API 25 or lower).
 *       When the receiver's process does not run, sysd starts it without a
 *       window ({@code start-process}); the broadcast is dropped for it
 *       when it does not attach in {@link #START_TIMEOUT_MS} or sysd
 *       refuses the start. The process is stopped when it has been idle a
 *       while ({@link ProcessStates}). Which packages may have a
 *       receiver is read from {@link ReceiverIndex}.</li>
 *   <li>Each receiving process has a queue of its own
 *       ({@link BroadcastQueues}): one that is slow or does not start holds
 *       back nothing of the others.</li>
 *   <li>Ordered broadcasts go to one receiver at a time, each finishing
 *       (finishReceiver) before the next, with its result passed on and
 *       abortBroadcast honored; the sender's result receiver gets the final
 *       result. A receiver that does not finish in
 *       {@link #FINISH_TIMEOUT_MS} is skipped, as Android's broadcast
 *       timeout does (without the ANR), and one whose process ends at
 *       once.</li>
 *   <li>{@code FLAG_RECEIVER_REPLACE_PENDING} and the delivery group policy
 *       {@code DELIVERY_GROUP_POLICY_MOST_RECENT} replace older broadcasts
 *       of the same sender and group that a receiver did not get yet.</li>
 *   <li>Sticky broadcasts: the battery's current state (ADR 0139) and the
 *       sticky intents sent by the system or by apps holding
 *       BROADCAST_STICKY, one per {@link Intent#filterEquals} (a newer one
 *       replaces it, unbroadcastIntent removes it). registerReceiver
 *       returns the first sticky intent its filter matches and delivers
 *       each one to the new receiver, as Android does.</li>
 *   <li>Protected broadcasts (the framework manifest's
 *       {@code protected-broadcast} actions) are refused from apps.</li>
 * </ul>
 *
 * <p>Not kept: the priority of foreground broadcasts, the merging delivery
 * group policy and the other broadcast options' policies.
 */
public final class Broadcasts {
    private static final String TAG = "AndrunaBroadcasts";
    /** Android's foreground broadcast timeout. */
    static final long FINISH_TIMEOUT_MS = 10_000;
    /** How long a broadcast waits for a receiver's process sysd starts. */
    static final long START_TIMEOUT_MS = 30_000;

    /** The app processes. */
    public interface Processes {
        /** A running process of the package, the main one before others, or null. */
        ProcessRecord running(String packageName);

        List<ProcessRecord> all();

        /** The process when it is bound and ready for receivers, or null. */
        ProcessRecord bound(ProcessKey key);

        /**
         * Waits for the process to be bound: the running one, else
         * one sysd starts without a window for {@code reason} (at most
         * {@code timeoutMs}); null when it did not come.
         */
        ProcessRecord start(ProcessKey key, String reason, long timeoutMs, long asked);

        /** The stops of packages; {@code asked} above is its {@link PackageStops#now}. */
        PackageStops stops();

        /** A receiver runs in {@code process}, or does not any more. */
        void work(ProcessRecord process, boolean begins);
    }

    private static final class Registered {
        final IIntentReceiver receiver;
        final ProcessRecord proc;
        final List<IntentFilter> filters = new ArrayList<>();
        final String permission;
        final boolean exported;

        Registered(IIntentReceiver receiver, ProcessRecord proc, String permission, boolean exported) {
            this.receiver = receiver;
            this.proc = proc;
            this.permission = permission;
            this.exported = exported;
        }
    }

    /**
     * One receiver a broadcast goes to: a registered one in its process, or
     * a manifest one (whose process may not run yet: {@code proc} null).
     */
    private static final class Target implements BroadcastQueues.Receiver<ProcessRecord> {
        final ProcessRecord proc;
        final Registered registered;
        final ActivityInfo manifest;
        /** The process it runs in, which names its queue. */
        final ProcessKey key;
        /** The last stop before its broadcast was sent ({@link PackageStops#now}). */
        final long asked;

        Target(ProcessRecord proc, Registered registered) {
            this(proc, registered, null, proc.key, 0);
        }

        /** A manifest receiver, which runs in the process {@code key}. */
        Target(ActivityInfo manifest, ProcessKey key, long asked) {
            this(null, null, manifest, key, asked);
        }

        private Target(ProcessRecord proc, Registered registered, ActivityInfo manifest,
                ProcessKey key, long asked) {
            this.asked = asked;
            this.key = key;
            this.proc = proc;
            this.registered = registered;
            this.manifest = manifest;
        }

        @Override
        public String process() {
            return key.toString();
        }

        @Override
        public ProcessRecord owner() {
            return proc;
        }

        @Override
        public boolean same(BroadcastQueues.Receiver<ProcessRecord> o) {
            Target t = (Target) o;
            return manifest != null ? t.manifest != null
                    && manifest.packageName.equals(t.manifest.packageName)
                    && manifest.name.equals(t.manifest.name) : registered == t.registered;
        }

        @Override
        public String toString() {
            return manifest != null ? manifest.name : "receiver of " + proc.packageName;
        }
    }

    /** The result an ordered broadcast carries from receiver to receiver. */
    private static final class Result {
        final int code;
        final String data;
        final Bundle extras;

        Result(int code, String data, Bundle extras) {
            this.code = code;
            this.data = data;
            this.extras = extras;
        }
    }

    /** One broadcast that was sent. */
    private static final class Sent extends BroadcastQueues.Broadcast<ProcessRecord> {
        final Intent intent;
        final boolean sticky;
        final IIntentReceiver resultTo;
        final int senderUid;
        final String senderPackage;
        /** The process {@link #resultTo} is of; null when it is not known. */
        final ProcessRecord sender;
        final BroadcastOptions options;

        Sent(Intent intent, List<Target> targets, boolean sticky, IIntentReceiver resultTo,
                Result result, boolean ordered, int senderUid, String senderPackage,
                ProcessRecord sender, BroadcastOptions options) {
            super(targets, ordered,
                    !sticky && (intent.getFlags() & Intent.FLAG_RECEIVER_REPLACE_PENDING) != 0,
                    options != null && options.getDeliveryGroupPolicy()
                            == BroadcastOptions.DELIVERY_GROUP_POLICY_MOST_RECENT, result);
            this.intent = intent;
            this.sticky = sticky;
            this.resultTo = resultTo;
            this.senderUid = senderUid;
            this.senderPackage = senderPackage;
            this.sender = sender;
            this.options = options;
        }

        private String groupKey() {
            return options != null ? options.getDeliveryGroupMatchingKey() : null;
        }

        /** As BroadcastRecord.matchesDeliveryGroup. */
        @Override
        boolean sameGroup(BroadcastQueues.Broadcast<ProcessRecord> o) {
            Sent older = (Sent) o;
            if (senderUid != older.senderUid || older.sticky) {
                return false;
            }
            IntentFilter filter = options != null ? options.getDeliveryGroupMatchingFilter()
                    : null;
            if (groupKey() == null && older.groupKey() == null && filter == null) {
                return intent.filterEquals(older.intent);
            }
            return (filter == null || filter.asPredicate().test(older.intent))
                    && Objects.equals(groupKey(), older.groupKey());
        }
    }

    private final Packages mPackages;
    private final Processes mProcesses;
    private final Map<IBinder, Registered> mRegistered = new HashMap<>();
    /** The sticky intents kept (the battery's is not: it is read when asked). */
    private final List<Intent> mSticky = new ArrayList<>();
    private final BroadcastQueues<ProcessRecord> mQueues =
            new BroadcastQueues<>(new Delivery(), FINISH_TIMEOUT_MS);
    /** The actions of the packages' manifest receivers; in memory until {@link #setIndexFile}. */
    private volatile ReceiverIndex mIndex;
    /** Every delivery is made on this thread. */
    private final ScheduledExecutorService mThread = daemon("broadcasts");
    private ScheduledFuture<?> mNext;
    /** Waits for the processes of receivers (at most {@link BroadcastQueues#MAX_STARTS}). */
    private final java.util.concurrent.ExecutorService mStarts =
            Executors.newCachedThreadPool(r -> {
                Thread t = new Thread(r, "broadcast-starts");
                t.setDaemon(true);
                return t;
            });

    private static ScheduledExecutorService daemon(String name) {
        return Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, name);
            t.setDaemon(true);
            return t;
        });
    }

    public Broadcasts(Packages packages, Processes processes) {
        mPackages = packages;
        mProcesses = processes;
        setIndexFile(null);
    }

    /** Where the index of manifest receivers is kept across runs. */
    void setIndexFile(File file) {
        mIndex = new ReceiverIndex(file, new ReceiverIndex.Source() {
            @Override
            public String stamp(String packageName) {
                return packageName.equals(Packages.FRAMEWORK) ? null
                        : mPackages.stamp(packageName);
            }

            @Override
            public Set<String> actions(String packageName) {
                return receiverActions(packageName);
            }
        });
    }

    /** The package's APKs were replaced or removed. */
    void packageFilesChanged(String packageName) {
        mIndex.forget(packageName);
    }

    private Set<String> receiverActions(String packageName) {
        PackageParser.Package p = mPackages.get(packageName);
        if (p == null) {
            return null;
        }
        Set<String> out = new HashSet<>();
        for (PackageParser.Activity a : p.receivers) {
            for (IntentFilter f : a.intents) {
                for (int i = 0; i < f.countActions(); i++) {
                    out.add(f.getAction(i));
                }
            }
        }
        return out;
    }

    /** Has the broadcast thread do what can be done now. */
    private void poke() {
        mThread.execute(this::run);
    }

    /** On the broadcast thread. */
    private void run() {
        if (mNext != null) {
            mNext.cancel(false);
            mNext = null;
        }
        long now = android.os.SystemClock.uptimeMillis();
        long next;
        try {
            next = mQueues.run(now);
        } catch (RuntimeException e) {
            // The one broadcast is lost, not the thread.
            Slog.wtf(TAG, "a broadcast failed", e);
            poke();
            return;
        }
        if (next != BroadcastQueues.NEVER) {
            mNext = mThread.schedule(this::run, Math.max(1, next - now), TimeUnit.MILLISECONDS);
        }
    }

    private static volatile java.util.function.Supplier<Intent> sBattery;

    /** The source of the sticky {@code ACTION_BATTERY_CHANGED} intent. */
    static void setBatteryState(java.util.function.Supplier<Intent> battery) {
        sBattery = battery;
    }

    /** The sticky intents {@code filter} matches, the battery's first. */
    private List<Intent> sticky(IntentFilter filter) {
        List<Intent> out = new ArrayList<>();
        if (filter == null) {
            return out;
        }
        java.util.function.Supplier<Intent> b = sBattery;
        if (b != null && filter.hasAction(Intent.ACTION_BATTERY_CHANGED)) {
            Intent i = b.get();
            if (i != null) {
                out.add(i);
            }
        }
        synchronized (mSticky) {
            for (Intent i : mSticky) {
                if (filter.match(i.getAction(), i.getType(), i.getScheme(), i.getData(),
                        i.getCategories(), TAG) >= 0) {
                    out.add(new Intent(i));
                }
            }
        }
        return out;
    }

    /**
     * registerReceiver: adds {@code filter} for {@code receiver}; returns
     * the first sticky intent the filter matches, or null. Each matching
     * sticky intent is also delivered to the receiver.
     */
    public Intent register(ProcessRecord proc, IIntentReceiver receiver, IntentFilter filter,
            String permission, int flags) {
        List<Intent> sticky = sticky(filter);
        Intent first = sticky.isEmpty() ? null : sticky.get(0);
        if (receiver == null || filter == null) {
            return first;
        }
        // RECEIVER_NOT_EXPORTED; ContextImpl already requires one of the
        // two flags from apps targeting API 34 or higher.
        boolean exported = (flags & Context.RECEIVER_NOT_EXPORTED) == 0;
        Registered r;
        synchronized (this) {
            IBinder b = receiver.asBinder();
            r = mRegistered.get(b);
            if (r == null) {
                r = new Registered(receiver, proc, permission, exported);
                mRegistered.put(b, r);
                try {
                    b.linkToDeath(() -> unregister(receiver), 0);
                } catch (RemoteException e) {
                    mRegistered.remove(b);
                    return null;
                }
            }
            r.filters.add(new IntentFilter(filter));
        }
        for (Intent i : sticky) {
            // With the process's other broadcasts, in order.
            mQueues.enqueue(new Sent(i, List.of(new Target(proc, r)), true, null,
                    new Result(0, null, null), false, Process.SYSTEM_UID, Packages.FRAMEWORK,
                    null, null));
        }
        poke();
        return first;
    }

    public synchronized void unregister(IIntentReceiver receiver) {
        if (receiver != null) {
            mRegistered.remove(receiver.asBinder());
        }
    }

    /**
     * {@code package-reset}: the package's runtime receivers go (its
     * process was stopped; its death may not have been seen yet), and the
     * broadcasts waiting for it.
     */
    public Map<String, Integer> forgetPackage(String packageName) {
        mQueues.forget(name -> ProcessKey.parse(name).packageName.equals(packageName));
        poke();
        synchronized (this) {
            int before = mRegistered.size();
            mRegistered.values().removeIf(r -> r.proc.packageName.equals(packageName));
            return Map.of("receivers", before - mRegistered.size());
        }
    }

    /** {@code packageName} was stopped: what waits for its receivers is over, as on Android. */
    void packageStopped(String packageName) {
        PackageStops stops = mProcesses.stops();
        mQueues.stopped(r -> {
            Target t = (Target) r;
            // One sent since the stop goes to the next process.
            return t.key.packageName.equals(packageName) && (t.proc != null
                    ? stops.fromStopped(t.proc.pid) : stops.since(packageName, t.asked));
        });
        poke();
    }

    /** The receivers of a process that ended. */
    public void processDied(ProcessRecord proc) {
        synchronized (this) {
            mRegistered.values().removeIf(r -> r.proc == proc);
        }
        mQueues.died(proc.key.toString(), proc);
        poke();
    }

    /**
     * The framework manifest's protected broadcast actions, read from
     * framework-res's manifest ({@link PlatformPermissions}): the legacy
     * PackageParser refuses that manifest, so the platform package is never
     * parsed (empty when framework-res cannot be read).
     */
    private static Set<String> protectedActions() {
        return PlatformPermissions.get().protectedBroadcasts;
    }

    /**
     * Refuses a broadcast {@code senderUid} may not send: a protected
     * action from an app, as Android's broadcastIntent does.
     */
    public void checkSender(Intent intent, int senderUid, int senderPid) {
        String action = intent.getAction();
        if (senderUid >= Process.FIRST_APPLICATION_UID
                && !BroadcastRules.maySend(action, senderUid, protectedActions())) {
            throw new SecurityException("Permission Denial: not allowed to send broadcast "
                    + action + " from pid=" + senderPid + ", uid=" + senderUid);
        }
    }

    /** Keeps {@code intent} as a sticky one, replacing an equal one. */
    public void addSticky(Intent intent) {
        Intent copy = new Intent(intent);
        synchronized (mSticky) {
            mSticky.removeIf(i -> i.filterEquals(copy));
            mSticky.add(copy);
        }
    }

    /** unbroadcastIntent: the sticky intent equal to {@code intent} goes. */
    public void removeSticky(Intent intent) {
        synchronized (mSticky) {
            mSticky.removeIf(i -> i.filterEquals(intent));
        }
    }

    /**
     * Sends a broadcast from {@code senderUid}; it is delivered on the
     * broadcast thread. Returns {@link ActivityManager#BROADCAST_SUCCESS}.
     */
    public int send(Intent intent, String resolvedType, IIntentReceiver resultTo, int resultCode,
            String resultData, Bundle extras, String[] requiredPermissions, boolean ordered,
            int senderUid, String senderPackage) {
        return send(intent, resolvedType, resultTo, resultCode, resultData, extras,
                requiredPermissions, ordered, senderUid, senderPackage, null, null,
                Integer.MAX_VALUE, null);
    }

    /**
     * As above; {@code sender} is the process that sent it and gets the
     * result, null when it is not known. To the receivers of {@code onlyPackages} alone when it is
     * not null (BroadcastOptions.setIncludedPackages), and to manifest
     * receivers only of apps that target {@code maxManifestSdk} or lower
     * (BroadcastOptions.setMaxManifestReceiverApiLevel). Of
     * {@code options} (may be null) the delivery group is honored.
     */
    public int send(Intent intent, String resolvedType, IIntentReceiver resultTo, int resultCode,
            String resultData, Bundle extras, String[] requiredPermissions, boolean ordered,
            int senderUid, String senderPackage, ProcessRecord sender,
            java.util.Collection<String> onlyPackages, int maxManifestSdk,
            BroadcastOptions options) {
        return send(intent, resolvedType, resultTo, resultCode, resultData, extras,
                requiredPermissions, ordered, senderUid, senderPackage, sender, onlyPackages,
                maxManifestSdk, options, null);
    }

    /** The system's {@code intent}, to the receivers whose uid {@code mayReceive}. */
    void sendTo(Intent intent, java.util.function.IntPredicate mayReceive) {
        send(intent, null, null, 0, null, null, null, false, android.os.Process.SYSTEM_UID,
                "android", null, null, Integer.MAX_VALUE, null, mayReceive);
    }

    private int send(Intent intent, String resolvedType, IIntentReceiver resultTo, int resultCode,
            String resultData, Bundle extras, String[] requiredPermissions, boolean ordered,
            int senderUid, String senderPackage, ProcessRecord sender,
            java.util.Collection<String> onlyPackages, int maxManifestSdk,
            BroadcastOptions options, java.util.function.IntPredicate mayReceive) {
        long asked = mProcesses.stops().now();
        if (sender != null && mProcesses.stops().fromStopped(sender.pid)
                || mProcesses.stops().fromStopped(android.os.Binder.getCallingPid())) {
            return ActivityManager.BROADCAST_SUCCESS;
        }
        Intent copy = new Intent(intent);
        List<Target> targets = targets(copy, resolvedType, requiredPermissions, senderUid,
                maxManifestSdk, asked);
        if (onlyPackages != null) {
            targets.removeIf(t -> !onlyPackages.contains(t.manifest != null
                    ? t.manifest.packageName : t.proc.packageName));
        }
        if (mayReceive != null) {
            targets.removeIf(t -> !mayReceive.test(t.manifest != null
                    ? t.manifest.applicationInfo.uid : t.proc.uid));
        }
        Slog.i(TAG, "broadcast " + copy.getAction() + " from " + senderPackage + " to "
                + targets.size() + " receiver(s)" + (ordered ? ", ordered" : ""));
        mQueues.enqueue(new Sent(copy, targets, false, resultTo,
                new Result(resultCode, resultData, extras), ordered || resultTo != null,
                senderUid, senderPackage, sender, options));
        poke();
        return ActivityManager.BROADCAST_SUCCESS;
    }

    /** finishReceiver: an ordered receiver (or a manifest receiver) is done. */
    public void finish(IBinder who, int code, String data, Bundle extras, boolean abort) {
        for (ProcessRecord p : mProcesses.all()) {
            if (p.thread.asBinder() == who) {
                mQueues.finished(p, new Result(code, data, extras), abort);
                poke();
                return;
            }
        }
    }

    private List<Target> targets(Intent intent, String resolvedType, String[] required,
            int senderUid, int maxManifestSdk, long asked) {
        List<Target> out = new ArrayList<>();
        ComponentName cn = intent.getComponent();
        String pkg = cn != null ? cn.getPackageName() : intent.getPackage();
        if (cn == null) {
            synchronized (this) {
                for (Registered r : mRegistered.values()) {
                    if (pkg != null && !pkg.equals(r.proc.packageName)) {
                        continue;
                    }
                    if (!r.exported && !trusted(senderUid, r.proc.uid)) {
                        continue;
                    }
                    if (r.permission != null && Permissions.check(r.permission, senderUid)
                            != PackageManager.PERMISSION_GRANTED) {
                        continue;
                    }
                    if (!holdsAll(r.proc.uid, required) || !matches(r.filters, intent,
                            resolvedType)) {
                        continue;
                    }
                    out.add(new Target(r.proc, r));
                }
            }
        }
        if ((intent.getFlags() & Intent.FLAG_RECEIVER_REGISTERED_ONLY) != 0) {
            // Only receivers registered at run time: no process is started.
            return out;
        }
        if (pkg != null) {
            manifestTargets(pkg, intent, resolvedType, required, senderUid, false,
                    maxManifestSdk, asked, out);
        } else {
            // Implicit: the manifest receivers of every package, by
            // Android's rules for implicit broadcasts.
            ReceiverIndex index = mIndex;
            for (String p : mPackages.names()) {
                if (!index.mayReceive(p, intent.getAction())) {
                    continue;
                }
                manifestTargets(p, intent, resolvedType, required, senderUid, true,
                        maxManifestSdk, asked, out);
            }
            index.save();
        }
        return out;
    }

    /** The manifest receivers of {@code pkg} the broadcast goes to, into {@code out}. */
    private void manifestTargets(String pkg, Intent intent, String resolvedType,
            String[] required, int senderUid, boolean implicit, int maxManifestSdk,
            long asked, List<Target> out) {
        ComponentName cn = intent.getComponent();
        PackageParser.Package p = mPackages.get(pkg);
        if (p == null || p.receivers.isEmpty()) {
            return;
        }
        ProcessRecord proc = mProcesses.running(pkg);
        ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
        if (ai == null || ai.targetSdkVersion > maxManifestSdk) {
            return;
        }
        if (implicit && !BroadcastRules.implicitReachesManifest(intent.getAction(),
                intent.getFlags(), ai.targetSdkVersion, proc != null)) {
            return;
        }
        int uid = proc != null ? proc.uid : ai.uid;
        for (PackageParser.Activity a : p.receivers) {
            boolean hit = cn != null ? a.info.name.equals(cn.getClassName())
                    : matches(a.intents, intent, resolvedType);
            if (!hit || !mPackages.enabled(pkg, a.info, 0)) {
                // A receiver the app disabled gets nothing.
                continue;
            }
            if (!a.info.exported && !trusted(senderUid, uid)) {
                continue;
            }
            if (a.info.permission != null && Permissions.check(a.info.permission,
                    senderUid) != PackageManager.PERMISSION_GRANTED) {
                continue;
            }
            if (!holdsAll(uid, required)) {
                continue;
            }
            ActivityInfo info = new ActivityInfo(a.info);
            info.applicationInfo = ai;
            // The process its manifest names, when the broadcast is
            // delivered: it may start or end in between.
            out.add(new Target(info, mPackages.process(info), asked));
        }
    }

    private static boolean trusted(int senderUid, int receiverUid) {
        return senderUid == receiverUid || senderUid < Process.FIRST_APPLICATION_UID;
    }

    private static boolean holdsAll(int uid, String[] permissions) {
        if (permissions == null) {
            return true;
        }
        for (String p : permissions) {
            if (Permissions.check(p, uid) != PackageManager.PERMISSION_GRANTED) {
                return false;
            }
        }
        return true;
    }

    private static boolean matches(List<? extends IntentFilter> filters, Intent intent,
            String type) {
        for (IntentFilter f : filters) {
            if (f.match(intent.getAction(), type, intent.getScheme(), intent.getData(),
                    intent.getCategories(), TAG) >= 0) {
                return true;
            }
        }
        return false;
    }

    /** Until when an app may start services after a broadcast, by package. */
    private final Map<String, Long> mMayStart = new java.util.concurrent.ConcurrentHashMap<>();
    /** How long (the 10 s of Android's temporary allowlist for such broadcasts). */
    private static final long MAY_START_MS = 10_000;

    /**
     * Whether {@code pkg} got a broadcast a moment ago that allows it to
     * start services from the background: one of the system (the PC
     * started, the app was updated), or one sent with foreground priority
     * (a push message).
     */
    boolean mayStartServices(String pkg) {
        Long until = mMayStart.get(pkg);
        return until != null && android.os.SystemClock.elapsedRealtime() < until;
    }

    /** What the queues ask for, on the broadcast thread. */
    private final class Delivery implements BroadcastQueues.Host<ProcessRecord> {
        @Override
        public ProcessRecord running(String name) {
            return mProcesses.bound(ProcessKey.parse(name));
        }

        @Override
        public void start(String name, BroadcastQueues.Receiver<ProcessRecord> first) {
            long asked = ((Target) first).asked;
            mStarts.execute(() -> {
                ProcessKey key = ProcessKey.parse(name);
                boolean ok = mProcesses.start(key, "broadcast", START_TIMEOUT_MS, asked) != null;
                // One from before a stop ends with it; one sent since waits
                // for a start of its own.
                mQueues.started(name, ok || mProcesses.stops().since(key.packageName, asked));
                poke();
            });
        }

        @Override
        public boolean deliver(BroadcastQueues.Broadcast<ProcessRecord> b, int receiver, ProcessRecord proc) {
            Sent s = (Sent) b;
            Target t = (Target) b.receivers.get(receiver);
            Result r = (Result) b.result;
            Intent i = new Intent(s.intent);
            if (s.senderUid < android.os.Process.FIRST_APPLICATION_UID
                    || (s.intent.getFlags() & Intent.FLAG_RECEIVER_FOREGROUND) != 0) {
                mMayStart.put(proc.packageName,
                        android.os.SystemClock.elapsedRealtime() + MAY_START_MS);
            }
            if (t.manifest != null) {
                i.setComponent(new ComponentName(t.manifest.packageName, t.manifest.name));
                mProcesses.work(proc, true);
            }
            try {
                if (t.manifest != null) {
                    // Manifest receivers are delivered one at a time and
                    // report their end, as on Android (never "assumed
                    // delivered": the app sends finishReceiver only then).
                    proc.thread.scheduleReceiver(i, t.manifest,
                            CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO, r.code, r.data,
                            r.extras, s.ordered, false /* assumeDelivered */, Packages.USER,
                            ActivityManager.PROCESS_STATE_TOP, s.senderUid, s.senderPackage);
                    return true;
                }
                proc.thread.scheduleRegisteredReceiver(t.registered.receiver, i, r.code, r.data,
                        r.extras, s.ordered, s.sticky, !s.ordered /* assumeDelivered */,
                        Packages.USER, ActivityManager.PROCESS_STATE_TOP, s.senderUid,
                        s.senderPackage);
                // A registered receiver reports its end when the broadcast
                // is ordered.
                return s.ordered;
            } catch (RemoteException e) {
                Slog.w(TAG, "receiver " + t + " is gone: " + e);
                return false;
            }
        }

        @Override
        public void ended(BroadcastQueues.Broadcast<ProcessRecord> b, int receiver, ProcessRecord proc,
                BroadcastQueues.End end) {
            Target t = (Target) b.receivers.get(receiver);
            String what = "broadcast " + ((Sent) b).intent.getAction() + " for " + t;
            switch (end) {
                case NOT_STARTED:
                    Slog.w(TAG, what + ": its process did not start; not delivered");
                    return;
                case TIMED_OUT:
                    Slog.w(TAG, what + " did not finish in " + FINISH_TIMEOUT_MS
                            + " ms; skipped");
                    break;
                case DIED:
                    Slog.w(TAG, what + ": its process ended");
                    break;
                default:
                    break;
            }
            if (t.manifest != null && proc != null) {
                mProcesses.work(proc, false);
            }
        }

        @Override
        public void done(BroadcastQueues.Broadcast<ProcessRecord> b) {
            Sent s = (Sent) b;
            if (s.resultTo == null) {
                return;
            }
            Result r = (Result) b.result;
            try {
                // Through the process that sent it, as Android does: its
                // receiver dispatcher expects scheduleRegisteredReceiver.
                ProcessRecord sender = s.sender != null ? s.sender
                        : s.senderPackage != null ? mProcesses.running(s.senderPackage) : null;
                if (sender != null && sender.uid == s.senderUid) {
                    sender.thread.scheduleRegisteredReceiver(s.resultTo, s.intent, r.code, r.data,
                            r.extras, false, false, true /* assumeDelivered */, Packages.USER,
                            ActivityManager.PROCESS_STATE_TOP, s.senderUid, s.senderPackage);
                } else {
                    s.resultTo.performReceive(s.intent, r.code, r.data, r.extras, false, false,
                            Packages.USER);
                }
            } catch (RemoteException e) {
                Slog.w(TAG, "result receiver of " + s.senderPackage + " is gone");
            }
        }
    }
}
