package org.andruna.server;

import android.app.ActivityManager;
import android.app.IApplicationThread;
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

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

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
 *       When the receiver's process does not run, the broadcast thread
 *       asks sysd to start it without a window ({@code start-process}) and
 *       waits for it to attach, at most {@link #START_TIMEOUT_MS}, as
 *       Android's broadcast queue waits for a process it starts. The
 *       process is stopped when it has been idle a while
 *       ({@link BackgroundProcesses}).</li>
 *   <li>Ordered broadcasts go to one receiver at a time, each finishing
 *       (finishReceiver) before the next, with its result passed on and
 *       abortBroadcast honored; the sender's result receiver gets the final
 *       result. A receiver that does not finish in
 *       {@link #FINISH_TIMEOUT_MS} is skipped, as Android's broadcast
 *       timeout does (without the ANR).</li>
 *   <li>Every broadcast is delivered on one thread, in the order sent.</li>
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
 * <p>Not kept: the background and foreground queues, delivery groups and
 * the broadcast options' policies.
 */
public final class Broadcasts {
    private static final String TAG = "AndrunaBroadcasts";
    /** Android's foreground broadcast timeout. */
    static final long FINISH_TIMEOUT_MS = 10_000;
    /** How long a broadcast waits for a receiver's process sysd starts. */
    static final long START_TIMEOUT_MS = 30_000;

    /** A running app process. */
    public static final class Proc {
        public final String packageName;
        public final IApplicationThread app;
        public final int pid;
        public final int uid;

        public Proc(String packageName, IApplicationThread app, int pid, int uid) {
            this.packageName = packageName;
            this.app = app;
            this.pid = pid;
            this.uid = uid;
        }
    }

    /** The app processes, by package. */
    public interface Processes {
        Proc running(String packageName);

        List<Proc> all();

        /**
         * The package's process, bound and ready for receivers: the running
         * one, else one sysd starts without a window for {@code reason}
         * (waits at most {@code timeoutMs}); null when it did not come.
         */
        Proc start(String packageName, String reason, long timeoutMs);

        /** Background work for the package begins or ends (idle tracking). */
        void work(String packageName, boolean begins);
    }

    private static final class Registered {
        final IIntentReceiver receiver;
        final Proc proc;
        final List<IntentFilter> filters = new ArrayList<>();
        final String permission;
        final boolean exported;

        Registered(IIntentReceiver receiver, Proc proc, String permission, boolean exported) {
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
    private static final class Target {
        final Proc proc;
        final Registered registered;
        final ActivityInfo manifest;

        Target(Proc proc, Registered registered, ActivityInfo manifest) {
            this.proc = proc;
            this.registered = registered;
            this.manifest = manifest;
        }

        @Override
        public String toString() {
            return manifest != null ? manifest.name : "receiver of " + proc.packageName;
        }
    }

    /** What an ordered receiver finished with. */
    private static final class Finish {
        boolean done;
        int code;
        String data;
        Bundle extras;
        boolean abort;
    }

    private final Packages mPackages;
    private final Processes mProcesses;
    private final Map<IBinder, Registered> mRegistered = new HashMap<>();
    private final Map<IBinder, Finish> mWaiting = new HashMap<>();
    /** The sticky intents kept (the battery's is not: it is read when asked). */
    private final List<Intent> mSticky = new ArrayList<>();
    private volatile Set<String> mProtected;
    private final ExecutorService mQueue = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "broadcasts");
        t.setDaemon(true);
        return t;
    });

    public Broadcasts(Packages packages, Processes processes) {
        mPackages = packages;
        mProcesses = processes;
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
    public Intent register(Proc proc, IIntentReceiver receiver, IntentFilter filter,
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
        final Registered target = r;
        for (Intent i : sticky) {
            mQueue.execute(() -> {
                try {
                    proc.app.scheduleRegisteredReceiver(target.receiver, i, 0, null, null,
                            false /* ordered */, true /* sticky */, true /* assumeDelivered */,
                            Packages.USER, ActivityManager.PROCESS_STATE_TOP,
                            Process.SYSTEM_UID, Packages.FRAMEWORK);
                } catch (RemoteException e) {
                    Slog.w(TAG, "receiver of " + proc.packageName + " is gone");
                }
            });
        }
        return first;
    }

    public synchronized void unregister(IIntentReceiver receiver) {
        if (receiver != null) {
            mRegistered.remove(receiver.asBinder());
        }
    }

    /**
     * {@code package-reset}: the package's runtime receivers go (its
     * process was stopped; its death may not have been seen yet).
     */
    public synchronized Map<String, Integer> forgetPackage(String packageName) {
        int before = mRegistered.size();
        mRegistered.values().removeIf(r -> r.proc.packageName.equals(packageName));
        return Map.of("receivers", before - mRegistered.size());
    }

    /** The receivers of a process that ended. */
    public synchronized void processDied(Proc proc) {
        mRegistered.values().removeIf(r -> r.proc == proc);
    }

    /** The framework manifest's protected broadcast actions (empty until it is readable). */
    private Set<String> protectedActions() {
        Set<String> p = mProtected;
        if (p != null) {
            return p;
        }
        PackageParser.Package fw = mPackages.get(Packages.FRAMEWORK);
        if (fw == null) {
            // Not cached: framework-res may be readable later.
            return Collections.emptySet();
        }
        p = fw.protectedBroadcasts != null ? new HashSet<>(fw.protectedBroadcasts)
                : Collections.emptySet();
        mProtected = p;
        return p;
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
                requiredPermissions, ordered, senderUid, senderPackage, null, Integer.MAX_VALUE);
    }

    /**
     * As above, to the receivers of {@code onlyPackages} alone when it is
     * not null (BroadcastOptions.setIncludedPackages), and to manifest
     * receivers only of apps that target {@code maxManifestSdk} or lower
     * (BroadcastOptions.setMaxManifestReceiverApiLevel).
     */
    public int send(Intent intent, String resolvedType, IIntentReceiver resultTo, int resultCode,
            String resultData, Bundle extras, String[] requiredPermissions, boolean ordered,
            int senderUid, String senderPackage, java.util.Collection<String> onlyPackages,
            int maxManifestSdk) {
        Intent copy = new Intent(intent);
        List<Target> targets = targets(copy, resolvedType, requiredPermissions, senderUid,
                maxManifestSdk);
        if (onlyPackages != null) {
            targets.removeIf(t -> !onlyPackages.contains(t.manifest != null
                    ? t.manifest.packageName : t.proc.packageName));
        }
        Slog.i(TAG, "broadcast " + copy.getAction() + " from " + senderPackage + " to "
                + targets.size() + " receiver(s)" + (ordered ? ", ordered" : ""));
        mQueue.execute(() -> deliver(copy, targets, resultTo, resultCode, resultData, extras,
                ordered || resultTo != null, senderUid, senderPackage));
        return ActivityManager.BROADCAST_SUCCESS;
    }

    /** finishReceiver: an ordered receiver (or a manifest receiver) is done. */
    public void finish(IBinder who, int code, String data, Bundle extras, boolean abort) {
        synchronized (mWaiting) {
            Finish f = mWaiting.get(who);
            if (f == null) {
                // A receiver that was not waited for (one past its timeout).
                return;
            }
            f.done = true;
            f.code = code;
            f.data = data;
            f.extras = extras;
            f.abort = abort;
            mWaiting.notifyAll();
        }
    }

    private List<Target> targets(Intent intent, String resolvedType, String[] required,
            int senderUid, int maxManifestSdk) {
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
                    out.add(new Target(r.proc, r, null));
                }
            }
        }
        if ((intent.getFlags() & Intent.FLAG_RECEIVER_REGISTERED_ONLY) != 0) {
            // Only receivers registered at run time: no process is started.
            return out;
        }
        if (pkg != null) {
            manifestTargets(pkg, intent, resolvedType, required, senderUid, false,
                    maxManifestSdk, out);
        } else {
            // Implicit: the manifest receivers of every package, by
            // Android's rules for implicit broadcasts.
            for (String p : mPackages.names()) {
                manifestTargets(p, intent, resolvedType, required, senderUid, true,
                        maxManifestSdk, out);
            }
        }
        return out;
    }

    /** The manifest receivers of {@code pkg} the broadcast goes to, into {@code out}. */
    private void manifestTargets(String pkg, Intent intent, String resolvedType,
            String[] required, int senderUid, boolean implicit, int maxManifestSdk,
            List<Target> out) {
        ComponentName cn = intent.getComponent();
        PackageParser.Package p = mPackages.get(pkg);
        if (p == null || p.receivers.isEmpty()) {
            return;
        }
        Proc proc = mProcesses.running(pkg);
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
            // The process when the broadcast is delivered: it may start or
            // end in between.
            out.add(new Target(null, null, info));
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

    private void deliver(Intent intent, List<Target> targets, IIntentReceiver resultTo,
            int code, String data, Bundle extras, boolean ordered, int senderUid,
            String senderPackage) {
        for (Target t : targets) {
            Intent i = new Intent(intent);
            Proc proc = t.proc;
            String pkg = null;
            if (t.manifest != null) {
                pkg = t.manifest.packageName;
                i.setComponent(new ComponentName(pkg, t.manifest.name));
                // Started by sysd when it does not run (ADR 0104).
                proc = mProcesses.start(pkg, "broadcast", START_TIMEOUT_MS);
                if (proc == null) {
                    Slog.w(TAG, "manifest receiver " + t.manifest.name + " of " + pkg
                            + ": its process did not start; not delivered");
                    continue;
                }
                mProcesses.work(pkg, true);
            }
            // A manifest receiver always reports its end (finishReceiver);
            // a registered one when the broadcast is ordered.
            boolean waits = ordered || t.manifest != null;
            IBinder who = proc.app.asBinder();
            Finish f = new Finish();
            if (waits) {
                synchronized (mWaiting) {
                    mWaiting.put(who, f);
                }
            }
            try {
                if (t.manifest != null) {
                    // Manifest receivers are delivered one at a time and
                    // report their end, as on Android (never "assumed
                    // delivered": the app sends finishReceiver only then).
                    proc.app.scheduleReceiver(i, t.manifest,
                            CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO, code, data, extras,
                            ordered, false /* assumeDelivered */, Packages.USER,
                            ActivityManager.PROCESS_STATE_TOP, senderUid, senderPackage);
                } else {
                    proc.app.scheduleRegisteredReceiver(t.registered.receiver, i, code, data,
                            extras, ordered, false /* sticky */, !ordered /* assumeDelivered */,
                            Packages.USER, ActivityManager.PROCESS_STATE_TOP, senderUid,
                            senderPackage);
                }
            } catch (RemoteException e) {
                Slog.w(TAG, "receiver " + t + " is gone: " + e);
                waits = false;
            }
            if (waits && !await(who, f)) {
                Slog.w(TAG, "receiver " + t + " did not finish in " + FINISH_TIMEOUT_MS
                        + " ms; skipped");
            }
            synchronized (mWaiting) {
                mWaiting.remove(who);
            }
            if (pkg != null) {
                mProcesses.work(pkg, false);
            }
            if (ordered && f.done) {
                code = f.code;
                data = f.data;
                extras = f.extras;
                if (f.abort) {
                    break;
                }
            }
        }
        if (resultTo != null) {
            try {
                // Through the sender's process, as Android does: its
                // receiver dispatcher expects scheduleRegisteredReceiver.
                Proc sender = senderPackage != null ? mProcesses.running(senderPackage) : null;
                if (sender != null && sender.uid == senderUid) {
                    sender.app.scheduleRegisteredReceiver(resultTo, intent, code, data, extras,
                            false, false, true /* assumeDelivered */, Packages.USER,
                            ActivityManager.PROCESS_STATE_TOP, senderUid, senderPackage);
                } else {
                    resultTo.performReceive(intent, code, data, extras, false, false,
                            Packages.USER);
                }
            } catch (RemoteException e) {
                Slog.w(TAG, "result receiver of " + senderPackage + " is gone");
            }
        }
    }

    private boolean await(IBinder who, Finish f) {
        long end = System.currentTimeMillis() + FINISH_TIMEOUT_MS;
        synchronized (mWaiting) {
            while (!f.done) {
                long left = end - System.currentTimeMillis();
                if (left <= 0) {
                    return false;
                }
                try {
                    mWaiting.wait(left);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return false;
                }
            }
        }
        return true;
    }
}
