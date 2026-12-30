package org.andruna.server;

import android.app.ActivityManager;
import android.app.ApplicationErrorReport;
import android.app.ApplicationExitInfo;
import android.app.ContentProviderHolder;
import android.app.IActivityManager;
import android.app.IApplicationThread;
import android.app.IServiceConnection;
import android.content.ComponentName;
import android.content.IIntentSender;
import android.content.IIntentReceiver;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.ParceledListSlice;
import android.content.pm.PackageManager;
import android.content.pm.ProviderInfoList;
import android.content.res.CompatibilityInfo;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.ArrayMap;
import android.util.Slog;

import com.android.internal.os.ApplicationSharedMemory;

import org.andruna.server.gen.UnsupportedIActivityManager;

import java.io.FileDescriptor;
import java.io.IOException;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;

/**
 * {@code activity}: app processes attach here. On attachApplication the
 * process is matched to the launch sysd announced (its start sequence
 * number and uid), bound (bindApplication, as ActivityManagerService does)
 * and given its activity ({@link ActivityTaskManagerService#launch}).
 *
 * <p>Implemented: attachApplication, finishAttachApplication,
 * getContentProvider (the settings provider, the providers of sysd's data,
 * {@link BrokerProvider}, and providers app processes published; other
 * authorities have no provider: null, as for an authority nothing provides),
 * publishContentProviders, refContentProvider,
 * removeContentProvider, checkPermission, checkPermissionForDevice,
 * checkUriPermission (a provider's own permissions), handleApplicationCrash (logged; the
 * app's handler then ends its process), handleApplicationWtf (not fatal),
 * getCurrentUserId, setRenderThread; broadcasts (registerReceiver,
 * unregisterReceiver, broadcastIntent, finishReceiver: {@link Broadcasts})
 * and pending intents (getIntentSender, cancelIntentSender,
 * sendIntentSender: {@link IntentSenders}), ADR 0104; services, the
 * caller's own and other packages' exported ones, their processes started
 * through sysd (startService, stopService, stopServiceToken,
 * bindService, bindServiceInstance, unbindService, publishService,
 * unbindFinished, getServices (the caller's own): {@link AppServices});
 * getMyMemoryState (the process
 * state from its activities and services); getHistoricalProcessExitReasons
 * ({@link ExitRecords}); killBackgroundProcesses; setRequestedOrientation;
 * frozenBinderTransactionDetected (no app is ever frozen). Other methods:
 * Android's unsupported path.
 */
public final class ActivityManagerService extends UnsupportedIActivityManager {
    public static final String NAME = "activity";
    private static final String TAG = "AndrunaActivityManager";

    private final Control mControl;
    private final Packages mPackages;
    private final ActivityTaskManagerService mAtm;
    private final SettingsProvider mSettings;
    private final Map<String, SystemProvider> mBrokerProviders = new HashMap<>();
    private final Coverage mCoverage;
    private final SharedFeatures mSharedFeatures;
    private final FileDescriptor mSharedMemoryFd;
    /** Bound applications by start sequence, until finishAttachApplication. */
    private final ArrayMap<Long, ProcessRecord> mBinding = new ArrayMap<>();
    /** The providers of app processes, and who gets them (ADR 0196). */
    private final Providers mProviders;
    private final UriGrants mUriGrants;
    private final IntentSenders mIntentSenders = new IntentSenders();
    /** The attached app processes; guarded by itself. */
    private final ProcessTable<ProcessRecord> mProcs = new ProcessTable<>();
    private final PackageStops mStops;
    /** Processes sysd was asked to start without a window; with mProcs held. */
    private final java.util.Set<ProcessKey> mStarting = new java.util.HashSet<>();
    /** How many starts of each process failed; with mProcs held. */
    private final Map<ProcessKey, Integer> mStartFailures = new HashMap<>();
    /** Waits for the processes of services that are brought up, and of providers. */
    private final java.util.concurrent.ExecutorService mServiceStarts =
            java.util.concurrent.Executors.newCachedThreadPool(r -> {
                Thread t = new Thread(r, "service-starts");
                t.setDaemon(true);
                return t;
            });
    /** How important each process is, and which end (ADR 0187, stage 8). */
    private final ProcessStates mStates = new ProcessStates(new ProcessStates.Host() {
        @Override
        public Map<Integer, ProcessRanking.Facts> facts() {
            return processFacts();
        }

        @Override
        public void state(int pid, int state) {
            stateChanged(pid, state);
        }

        @Override
        public void uses(int pid, int uses) {
            usesChanged(pid, uses);
        }

        @Override
        public void trim(int pid, int level) {
            ProcessRecord p = procOf(pid);
            if (p != null) {
                Slog.i(TAG, "trim memory " + level + " in " + p);
                try {
                    p.thread.scheduleTrimMemory(level);
                } catch (RemoteException e) {
                    // It ended.
                }
            }
        }

        @Override
        public void idle(int pid) {
            stopIdleServices(pid);
        }

        @Override
        public void end(int pid, ProcessRanking.End.Why why) {
            endCached(pid, why);
        }
    });
    /** The uids of the apps the user hears. */
    private volatile java.util.function.Supplier<java.util.Set<Integer>> mAudible =
            java.util.Set::of;
    /**
     * Until when the services an app starts count as started while it is in
     * use, after the user clicked its notification; by package.
     */
    private final Map<String, Long> mClicked = new java.util.concurrent.ConcurrentHashMap<>();
    /** Android's BackgroundStartPrivileges after a notification's intent last as long. */
    private static final long CLICKED_MS = 10_000;
    /** Told when a package may use the location again. */
    private volatile java.util.function.Consumer<String> mLocationUsable = pkg -> { };
    private final Broadcasts mBroadcasts;
    /**
     * What to show in processes that got a window ({@code window-opened})
     * before they attached, by pid; guarded by {@link #mProcs}.
     */
    private final Map<Integer, Optional<String>> mOpened = new HashMap<>();
    private AppServices mAppServices;
    /** Why app processes ended; in memory only until {@link #setExitRecords}. */
    private volatile ExitRecords mExits = new ExitRecords(null, this::importanceOf);
    private volatile android.app.INotificationManager mNotifications;

    public ActivityManagerService(Control control, Packages packages,
            ActivityTaskManagerService atm, SettingsProvider settings, UriGrants uriGrants) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mStops = control.stops();
        mPackages = packages;
        mAtm = atm;
        // Without its window the process goes on for what it runs, or is
        // cached; a start of the app gives it a window.
        atm.setEmptyProcesses((pkg, pid) -> {
            ProcessRecord p = procOf(pid);
            if (p != null) {
                p.window = false;
                mStates.changed();
            }
        });
        atm.setStateListener(mStates::changed);
        // The processes that run now; one started later, for an alarm or a
        // message, is kept as any other.
        atm.setClosedApps((pkg, closed) -> {
            for (ProcessRecord p : processes(pkg)) {
                p.closed = closed;
            }
            mStates.changed();
        });
        // A removed task's package's services hear it (ActiveServices.cleanUpServices).
        atm.setRemovedTasks((pkg, base) -> {
            AppServices services = mAppServices;
            if (services != null) {
                services.taskRemoved(pkg, base);
            }
        });
        mSettings = settings;
        mUriGrants = uriGrants;
        mProviders = new Providers(packages, uriGrants, new Providers.Processes() {
            @Override
            public ProcessRecord start(ProcessKey key, long timeoutMs, long asked) {
                return startProcess(key, "provider", timeoutMs, asked);
            }

            @Override
            public PackageStops stops() {
                return mStops;
            }

            @Override
            public ProcessRecord of(int pid) {
                return procOf(pid);
            }
        }, mStates::changed);
        mBroadcasts = new Broadcasts(packages, new Broadcasts.Processes() {
            @Override
            public ProcessRecord running(String packageName) {
                List<ProcessRecord> all = processes(packageName);
                return all.isEmpty() ? null : all.get(0);
            }

            @Override
            public java.util.List<ProcessRecord> all() {
                synchronized (mProcs) {
                    return new java.util.ArrayList<>(mProcs.values());
                }
            }

            @Override
            public ProcessRecord bound(ProcessKey key) {
                synchronized (mProcs) {
                    return boundProcess(key);
                }
            }

            @Override
            public ProcessRecord start(ProcessKey key, String reason, long timeoutMs,
                    long asked) {
                return startProcess(key, reason, timeoutMs, asked);
            }

            @Override
            public PackageStops stops() {
                return mStops;
            }

            @Override
            public void work(ProcessRecord process, boolean begins) {
                synchronized (mProcs) {
                    process.receivers += begins ? 1 : -1;
                }
                mStates.changed();
            }
        });
        mIntentSenders.setTargets(new IntentSenders.Targets() {
            @Override
            public int broadcast(IntentSenders.Sender s, Intent intent, String resolvedType,
                    IIntentReceiver resultTo, String requiredPermission) {
                if (mStops.fromStopped(Binder.getCallingPid())) {
                    return ActivityManager.START_CANCELED;
                }
                return mBroadcasts.send(intent, resolvedType, resultTo, 0, null, null,
                        requiredPermission != null ? new String[] {requiredPermission} : null,
                        false, s.uid, s.packageName);
            }

            @Override
            public int startActivities(IntentSenders.Sender s, Intent[] intents,
                    String resolvedType, IntentSenders.Caller by) {
                return mAtm.startPendingIntent(s, intents, resolvedType, by);
            }

            @Override
            public void clicked(String packageName) {
                mClicked.put(packageName, android.os.SystemClock.elapsedRealtime() + CLICKED_MS);
            }

            @Override
            public int startService(IntentSenders.Sender s, Intent intent) {
                long asked = mStops.now();
                if (mStops.fromStopped(Binder.getCallingPid())) {
                    return ActivityManager.START_CANCELED;
                }
                // As its creator: the service its intent names (explicit,
                // or the first match in the named package).
                ComponentName cn = resolveService(intent, null);
                if (cn == null) {
                    Slog.w(TAG, "pending intent " + Links.describe(intent) + " of " + s.packageName
                            + ": no service");
                    return ActivityManager.START_INTENT_NOT_RESOLVED;
                }
                try {
                    return startServiceAs(cn, new Intent(intent).setComponent(cn), s.uid,
                            "service", false, inUse(s.packageName)
                                    || inUse(cn.getPackageName()), asked) != null
                                    ? ActivityManager.START_SUCCESS
                                    : ActivityManager.START_INTENT_NOT_RESOLVED;
                } catch (SecurityException e) {
                    Slog.w(TAG, "pending intent of " + s.packageName + ": " + e.getMessage());
                    return ActivityManager.START_PERMISSION_DENIED;
                }
            }
        });
        mCoverage = new Coverage(NAME, getClass(), IActivityManager.Stub.class);
        // The shared memory every app maps read-only in bindApplication: the
        // system features cache (SystemFeatures) and the
        // nonces of the property caches, as ActivityManagerService sets up.
        // The system server creates it once, as Android's SystemServer
        // does before the services start.
        ApplicationSharedMemory shm = ApplicationSharedMemory.create();
        ApplicationSharedMemory.setInstance(shm);
        // The SDK features the system declares (SystemFeatures, as
        // PackageManagerService.hasSystemFeature answers).
        mSharedFeatures = new SharedFeatures(shm);
        try {
            mSharedMemoryFd = shm.getReadOnlyFileDescriptor();
        } catch (IOException e) {
            throw new RuntimeException("cannot share the application shared memory", e);
        }
    }

    public Coverage coverage() {
        return mCoverage;
    }

    /** Serves {@code p} for its authorities. */
    public void addProvider(SystemProvider p) {
        for (String a : p.authorities()) {
            mBrokerProviders.put(a, p);
        }
        mUriGrants.addSystemProvider(p);
    }

    /** The pending intents (ADR 0097). */
    public IntentSenders intentSenders() {
        return mIntentSenders;
    }

    // --- pending intents (ADR 0097) ---------------------------------------------

    @Override
    public IIntentSender getIntentSenderWithFeature(int type, String packageName,
            String featureId, IBinder token, String resultWho, int requestCode, Intent[] intents,
            String[] resolvedTypes, int flags, Bundle options, int userId) {
        Callers.enforceNotIsolated("getIntentSender");
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, packageName);
        return mIntentSenders.get(type, packageName, uid, requestCode, intents, flags);
    }

    @Override
    public IIntentSender getIntentSender(int type, String packageName, IBinder token,
            String resultWho, int requestCode, Intent[] intents, String[] resolvedTypes,
            int flags, Bundle options, int userId) {
        return getIntentSenderWithFeature(type, packageName, null, token, resultWho,
                requestCode, intents, resolvedTypes, flags, options, userId);
    }

    @Override
    public void cancelIntentSender(IIntentSender sender) {
        mIntentSenders.cancel(sender, Binder.getCallingUid());
    }

    @Override
    public ActivityManager.PendingIntentInfo getInfoForIntentSender(IIntentSender sender) {
        return IntentSenders.info(sender);
    }

    @Override
    public Intent getIntentForIntentSender(IIntentSender sender) {
        // Android allows this to the system only (GET_INTENT_SENDER_INTENT).
        if (Binder.getCallingUid() >= android.os.Process.FIRST_APPLICATION_UID) {
            throw new SecurityException("getIntentForIntentSender needs GET_INTENT_SENDER_INTENT");
        }
        IntentSenders.Sender s = IntentSenders.of(sender);
        return s != null ? s.intent() : null;
    }

    /**
     * Whether the pending intent names its package or component (Android's
     * check; LocationManager requires it of location pending intents).
     */
    @Override
    public boolean isIntentSenderTargetedToPackage(IIntentSender sender) {
        IntentSenders.Sender s = IntentSenders.of(sender);
        Intent i = s != null ? s.intent() : null;
        return i != null && (i.getPackage() != null || i.getComponent() != null);
    }

    @Override
    public int sendIntentSender(IApplicationThread caller, IIntentSender target,
            IBinder allowlistToken, int code, Intent intent, String resolvedType,
            IIntentReceiver finishedReceiver, String requiredPermission, Bundle options) {
        IntentSenders.Sender s = IntentSenders.of(target);
        if (s == null) {
            // Another process's token: not one of ours (none exist).
            return ActivityManager.START_CANCELED;
        }
        IntentSenders.Caller by = new IntentSenders.Caller(Binder.getCallingUid());
        long ident = Binder.clearCallingIdentity();
        try {
            return s.dispatch(code, intent, resolvedType, finishedReceiver, requiredPermission,
                    by);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * The process {@code key}, bound and ready for receivers and
     * services: the running one, else one sysd starts without a window for
     * {@code reason} ({@code start-process}, ADR 0104), waiting at most
     * {@code timeoutMs} for it to attach. Null when it did not come; at once
     * when sysd refuses the start or the process ends before it attaches
     * ({@link #startFailed}), or when its package was stopped since the
     * start was {@code asked} for ({@link PackageStops#now}).
     */
    ProcessRecord startProcess(ProcessKey key, String reason, long timeoutMs, long asked) {
        long end = System.currentTimeMillis() + timeoutMs;
        synchronized (mProcs) {
            if (mStops.since(key.packageName, asked)) {
                return null;
            }
            ProcessRecord p = boundProcess(key);
            if (p != null) {
                return p;
            }
            int failures = mStartFailures.getOrDefault(key, 0);
            if (mStarting.add(key)) {
                Slog.i(TAG, "starting the process " + key.processName + " for a " + reason);
                Control.reply("start-process " + key.packageName + " " + key.processName
                        + " " + asked + " " + reason
                        + (mPackages.isIsolated(key) ? " isolated" : ""));
            }
            try {
                while (true) {
                    if (mStops.since(key.packageName, asked)) {
                        return null;
                    }
                    p = boundProcess(key);
                    if (p != null) {
                        return p;
                    }
                    if (mStartFailures.getOrDefault(key, 0) != failures) {
                        return null;
                    }
                    long left = end - System.currentTimeMillis();
                    if (left <= 0) {
                        Slog.w(TAG, "the process " + key.processName + " did not start in "
                                + timeoutMs + " ms");
                        Missing.count(android.os.Process.SYSTEM_UID,
                                NAME + ".startProcess.timeout");
                        return null;
                    }
                    mProcs.wait(left);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return null;
            } finally {
                mStarting.remove(key);
            }
        }
    }

    /**
     * The process {@code key} that was asked for does not come:
     * {@code start-failed} from sysd, or it ended before it attached. Who
     * waits for it goes on now, and the activities that waited for it are
     * gone ({@link ActivityTaskManagerService#startFailed}). Nothing when
     * its package was stopped since it was {@code asked} for: who waits now
     * waits for another start.
     */
    void startFailed(ProcessKey key, long asked, String reason) {
        if (mStops.since(key.packageName, asked)) {
            Slog.i(TAG, "the process " + key.processName + " from before a stop does not come: "
                    + reason);
            return;
        }
        Slog.w(TAG, "the process " + key.processName + " did not start: " + reason);
        mAtm.startFailed(key);
        synchronized (mProcs) {
            mStartFailures.merge(key, 1, Integer::sum);
            mProcs.notifyAll();
        }
    }

    /** The process {@code key} that may get calls for receivers and services. Locked. */
    private ProcessRecord boundProcess(ProcessKey key) {
        ProcessRecord p = mProcs.get(key);
        return p != null && p.bound && !p.stopped ? p : null;
    }

    /**
     * sysd stops {@code packageName} for {@code cause}; its processes end in
     * a moment. As in Android's force stop nothing goes to them any more,
     * and what waits for a process of it is over: also a start sysd was
     * asked for, which it refuses.
     */
    void packageStopped(String packageName, long number, String cause) {
        List<ProcessRecord> procs;
        synchronized (mProcs) {
            procs = mProcs.of(packageName);
            List<Integer> pids = new java.util.ArrayList<>();
            for (ProcessRecord p : procs) {
                p.stopped = true;
                pids.add(p.pid);
            }
            mStops.stopped(packageName, number, !ServiceRestart.jobsGoOn(cause), pids);
            mStarting.removeIf(k -> k.packageName.equals(packageName));
            mProcs.notifyAll();
        }
        for (ProcessRecord p : procs) {
            // First: the state before its end is still known.
            mExits.died(p.seq, p.pid);
            mProviders.processDied(p.pid);
        }
        if (mAppServices != null) {
            mAppServices.packageStopped(packageName, cause);
        }
        mBroadcasts.packageStopped(packageName);
        // Not on the thread that reads sysd's lines: this may ask sysd.
        mServiceStarts.execute(() -> {
            mAtm.packageStopped(packageName);
            procs.forEach(this::processEnded);
        });
    }

    /**
     * sysd's {@code process-exit}: what {@code cause} means for the
     * services of the process; {@code waiting} is the launch of one that ended
     * before it attached, else null. The death of its binder can be handled a second
     * later, when the app's next process may run already, so its end counts
     * from here.
     */
    void processExited(ProcessRun run, String cause, Control.Launch waiting) {
        if (waiting != null) {
            if (cause.equals("replaced")) {
                // One with a window is started in its place.
                return;
            }
            startFailed(run.key, waiting.stops, "it ended before it attached (" + cause + ")");
            return;
        }
        if (mAppServices != null) {
            mAppServices.exited(run, cause);
        }
        ProcessRecord p;
        synchronized (mProcs) {
            p = mProcs.run(run.key, run.pid);
        }
        // Not on the thread that reads sysd's lines: this may ask sysd.
        mServiceStarts.execute(() -> {
            if (p != null) {
                processEnded(p);
            }
            mAtm.processExited(run.pid, cause);
        });
    }

    ProcessStates states() {
        return mStates;
    }

    void setAudible(java.util.function.Supplier<java.util.Set<Integer>> uids) {
        mAudible = uids;
    }

    /** What every attached process shows and runs now, by pid. */
    private Map<Integer, ProcessRanking.Facts> processFacts() {
        Map<Integer, ProcessRanking.Facts> facts = new HashMap<>();
        java.util.List<ProcessRecord> procs;
        synchronized (mProcs) {
            procs = new java.util.ArrayList<>(mProcs.values());
            for (ProcessRecord p : procs) {
                ProcessRanking.Facts f = new ProcessRanking.Facts();
                f.app = p.appUid;
                f.main = p.isMain();
                // Unless its services say otherwise below.
                f.over = p.isolated() && p.bound;
                // Until it is bound, whoever asked for it waits.
                f.working = p.receivers > 0 || !p.bound;
                f.window = p.window;
                f.closed = p.closed;
                facts.put(p.pid, f);
            }
        }
        java.util.Set<Integer> audible = mAudible.get();
        for (ProcessRecord p : procs) {
            ProcessRanking.Facts f = facts.get(p.pid);
            f.activities = mAtm.activityProcessState(p.pid);
            f.audible = audible.contains(p.uid);
        }
        if (mAppServices != null) {
            mAppServices.addFacts(facts);
        }
        mProviders.addFacts(facts);
        return facts;
    }

    /** {@code pid} is in {@code state} now: the app's runtime and sysd follow it. */
    private void stateChanged(int pid, int state) {
        ProcessRecord p = procOf(pid);
        if (p == null) {
            return;
        }
        try {
            p.thread.setProcessState(state);
        } catch (RemoteException e) {
            return;
        }
        Control.reply("process-state " + p.run().words() + " "
                + (ProcessRanking.cached(state) ? "cached" : "used") + " " + state);
    }

    /** {@code pid} may use {@code uses} now: sysd, which captures for it, follows. */
    private void usesChanged(int pid, int uses) {
        ProcessRecord p = procOf(pid);
        if (p == null) {
            return;
        }
        Control.reply("while-in-use " + p.run().words() + " "
                + WhileInUse.words(uses));
        mUsesChanged.accept(p.packageName);
        if ((uses & WhileInUse.LOCATION) != 0) {
            mLocationUsable.accept(p.packageName);
        }
    }

    private volatile java.util.function.Consumer<String> mUsesChanged = p -> { };

    /** {@code listener} is told a package whose {@link #mayUse} changed. */
    void setUsesListener(java.util.function.Consumer<String> listener) {
        mUsesChanged = listener;
    }

    void setLocationUsableListener(java.util.function.Consumer<String> listener) {
        mLocationUsable = listener;
    }

    /**
     * Whether the app of {@code uid} may use what {@code uses} says now
     * ({@link WhileInUse}): one of its processes may, as Android asks by
     * uid; not one that does not run.
     */
    boolean mayUse(int uid, int uses) {
        java.util.List<Integer> pids = new java.util.ArrayList<>();
        synchronized (mProcs) {
            for (ProcessRecord p : mProcs.values()) {
                if (p.uid == uid) {
                    pids.add(p.pid);
                }
            }
        }
        return pids.stream().anyMatch(pid -> mStates.mayUse(pid, uses));
    }

    /**
     * Whether a service {@code pkg} starts now may use the camera, the
     * microphone and the location once it is in the foreground, as
     * ActiveServices' shouldAllowFgsWhileInUsePermissionLocked: an activity
     * of the app is in sight, or the user just clicked its notification.
     */
    private boolean inUse(String pkg) {
        Long clicked = mClicked.get(pkg);
        if (clicked != null && android.os.SystemClock.elapsedRealtime() < clicked) {
            return true;
        }
        return pkg != null && processes(pkg).stream().anyMatch(p -> mStates.visible(p.pid));
    }

    /**
     * The app of {@code pid} is idle: from API 26 on its started services
     * stop, as ActiveServices.stopInBackgroundLocked, but also for the apps on
     * the power-save allowlist, which Android leaves running: see the debt
     * "Background start rules, the rest".
     */
    private void stopIdleServices(int pid) {
        ProcessRecord p = procOf(pid);
        if (p != null && mAppServices != null
                && targetSdk(p.packageName) >= Build.VERSION_CODES.O) {
            mAppServices.stopInBackground(pid);
        }
    }

    private int targetSdk(String pkg) {
        ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
        return ai != null ? ai.targetSdkVersion : 0;
    }

    /** Ends a process nobody needs, or for memory. */
    private void endCached(int pid, ProcessRanking.End.Why why) {
        ProcessRecord p = procOf(pid);
        if (p == null) {
            return;
        }
        switch (why) {
            case LOW_MEMORY:
                if (mAppServices != null) {
                    // Its sticky services come back when there is memory.
                    mAppServices.exited(p.run(), "killed");
                }
                killProcess(p, "memory", ApplicationExitInfo.REASON_LOW_MEMORY,
                        ExitRecords.SUBREASON_UNKNOWN, "low memory");
                break;
            case TOO_MANY:
                killProcess(p, "idle", ApplicationExitInfo.REASON_OTHER,
                        ApplicationExitInfo.SUBREASON_TOO_MANY_CACHED,
                        "too many cached (at most " + mStates.limits().cached + ", "
                                + mStates.limits().cachedPerApp + " of an app)");
                break;
            case TOO_LARGE:
                killProcess(p, "idle", ApplicationExitInfo.REASON_OTHER,
                        ApplicationExitInfo.SUBREASON_TOO_MANY_CACHED,
                        "cached processes beside main ones have more than "
                                + (mStates.limits().cachedMemory >> 20) + " MB");
                break;
            case OVER:
                killProcess(p, "idle", ApplicationExitInfo.REASON_OTHER,
                        ApplicationExitInfo.SUBREASON_ISOLATED_NOT_NEEDED,
                        "isolated not needed");
                break;
            case CLOSED:
                killProcess(p, "closed", ApplicationExitInfo.REASON_USER_REQUESTED,
                        ExitRecords.SUBREASON_REMOVE_TASK, "remove task");
                break;
            default:
                killProcess(p, "idle", ApplicationExitInfo.REASON_OTHER,
                        ExitRecords.SUBREASON_TRIM_EMPTY,
                        "empty for " + ProcessRanking.MAX_CACHED_MS / 1000 + "s");
                break;
        }
    }

    // --- broadcasts (ADR 0104) --------------------------------------------------

    /**
     * Sends a broadcast from the system (uid 1000, package "android") to the
     * receivers that match it, as Context.sendBroadcastAsUser does in
     * Android's system server.
     */
    /**
     * Windows' proxy changed (ADR 0148): every app process reloads its
     * proxy (IApplicationThread.updateHttpProxy) and PROXY_CHANGE_ACTION
     * goes out with the new ProxyInfo, as on Android. With a package, only
     * that app's changed (ADR 0250).
     */
    public void proxyChanged(String packageName, android.net.ProxyInfo info) {
        java.util.List<IApplicationThread> apps = new java.util.ArrayList<>();
        synchronized (mProcs) {
            for (ProcessRecord p : mProcs.values()) {
                if (packageName == null || packageName.equals(p.packageName)) {
                    apps.add(p.thread);
                }
            }
        }
        for (IApplicationThread app : apps) {
            try {
                app.updateHttpProxy();
            } catch (RemoteException e) {
                // The process is gone.
            }
        }
        Intent i = new Intent(android.net.Proxy.PROXY_CHANGE_ACTION);
        i.addFlags(Intent.FLAG_RECEIVER_REPLACE_PENDING);
        i.putExtra(android.net.Proxy.EXTRA_PROXY_INFO, info);
        i.setPackage(packageName);
        sendSystemBroadcast(i);
    }

    /**
     * The system locales changed (ADR 0139): every process gets the new
     * global configuration, its activities are brought to it, and
     * ACTION_LOCALE_CHANGED goes out, as Android's
     * ActivityTaskManagerService.updateGlobalConfigurationLocked does.
     */
    public void systemLocalesChanged() {
        java.util.List<ProcessRecord> procs;
        synchronized (mProcs) {
            procs = new java.util.ArrayList<>(mProcs.values());
        }
        for (ProcessRecord p : procs) {
            mAtm.updateProcessConfiguration(p.key, p.pid, p.thread);
            mAtm.onAppLocalesChanged(p.packageName);
        }
        Intent i = new Intent(Intent.ACTION_LOCALE_CHANGED);
        i.addFlags(Intent.FLAG_RECEIVER_REPLACE_PENDING | Intent.FLAG_RECEIVER_FOREGROUND);
        sendSystemBroadcast(i);
    }

    /**
     * Windows' clock has {@code hours} ("12", "24" or "-") now: as when the
     * user turns the 24 hour clock on or off in Android's settings.
     */
    public void clockChanged(String hours) {
        if (!mSettings.setClock(hours)) {
            return;
        }
        String clock = mSettings.coreSettings().getString(
                android.provider.Settings.System.TIME_12_24);
        int pref = clock == null ? Intent.EXTRA_TIME_PREF_VALUE_USE_LOCALE_DEFAULT
                : clock.equals("24") ? Intent.EXTRA_TIME_PREF_VALUE_USE_24_HOUR
                : Intent.EXTRA_TIME_PREF_VALUE_USE_12_HOUR;
        java.util.List<ProcessRecord> procs;
        synchronized (mProcs) {
            procs = new java.util.ArrayList<>(mProcs.values());
        }
        for (ProcessRecord p : procs) {
            try {
                p.thread.updateTimePrefs(pref);
            } catch (android.os.RemoteException e) {
                // The process ended.
            }
        }
        if (!procs.isEmpty()) {
            Intent i = new Intent(Intent.ACTION_TIME_CHANGED);
            i.addFlags(Intent.FLAG_RECEIVER_FOREGROUND);
            i.putExtra(Intent.EXTRA_TIME_PREF_24_HOUR_FORMAT, pref);
            sendSystemBroadcast(i);
        }
    }

    /**
     * CONNECTIVITY_ACTION (ADR 0188): sticky, and to manifest receivers
     * only of apps that target API 23 or lower, as Android's
     * ConnectivityService sends it.
     */
    public void sendConnectivityBroadcast(Intent intent) {
        mBroadcasts.addSticky(intent);
        mBroadcasts.send(intent, null, null, 0, null, null, null, false,
                android.os.Process.SYSTEM_UID, "android", null, null,
                android.os.Build.VERSION_CODES.M, null);
    }

    /** As {@link #sendSystemBroadcast}; who registers later gets it too. */
    void sendStickySystemBroadcast(Intent intent) {
        mBroadcasts.addSticky(intent);
        sendSystemBroadcast(intent);
    }

    public void sendSystemBroadcast(Intent intent) {
        mBroadcasts.send(intent, null, null, 0, null, null, null, false,
                android.os.Process.SYSTEM_UID, "android");
    }

    private ProcessRecord procOf(IApplicationThread caller, String callerPackage, int uid) {
        synchronized (mProcs) {
            for (ProcessRecord p : mProcs.values()) {
                if (caller != null && p.thread.asBinder() == caller.asBinder()) {
                    return p;
                }
            }
        }
        throw new SecurityException("uid " + uid + " (" + callerPackage
                + ") is not an attached app process");
    }

    @Override
    public Intent registerReceiverWithFeature(IApplicationThread caller, String callerPackage,
            String callingFeatureId, String receiverId, IIntentReceiver receiver,
            IntentFilter filter, String requiredPermission, int userId, int flags) {
        Callers.enforceNotIsolated("registerReceiver");
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callerPackage);
        return mBroadcasts.register(procOf(caller, callerPackage, uid), receiver, filter,
                requiredPermission, flags);
    }

    @Override
    public Intent registerReceiver(IApplicationThread caller, String callerPackage,
            IIntentReceiver receiver, IntentFilter filter, String requiredPermission, int userId,
            int flags) {
        return registerReceiverWithFeature(caller, callerPackage, null, null, receiver, filter,
                requiredPermission, userId, flags);
    }

    @Override
    public void unregisterReceiver(IIntentReceiver receiver) {
        mBroadcasts.unregister(receiver);
    }

    @Override
    public int broadcastIntentWithFeature(IApplicationThread caller, String callingFeatureId,
            Intent intent, String resolvedType, IIntentReceiver resultTo, int resultCode,
            String resultData, Bundle map, String[] requiredPermissions,
            String[] excludedPermissions, String[] excludedPackages, int appOp, Bundle options,
            boolean serialized, boolean sticky, int userId) {
        Callers.enforceNotIsolated("broadcastIntent");
        if (mStops.fromStopped(Binder.getCallingPid())) {
            return ActivityManager.BROADCAST_SUCCESS;
        }
        int uid = Binder.getCallingUid();
        ProcessRecord process = senderProcess(caller);
        String sender = process != null ? process.packageName
                : uid < android.os.Process.FIRST_APPLICATION_UID ? Packages.FRAMEWORK : null;
        // Apps may not send protected broadcasts (the framework manifest's
        // list) nor, without BROADCAST_STICKY, sticky ones.
        mBroadcasts.checkSender(intent, uid, Binder.getCallingPid());
        if (sticky) {
            boolean holds = Permissions.check(android.Manifest.permission.BROADCAST_STICKY, uid)
                    == PackageManager.PERMISSION_GRANTED;
            if (!BroadcastRules.maySendSticky(uid, holds)) {
                throw new SecurityException("Permission Denial: broadcastIntent() requesting a"
                        + " sticky broadcast from uid " + uid + " requires "
                        + android.Manifest.permission.BROADCAST_STICKY);
            }
            if (requiredPermissions != null && requiredPermissions.length > 0) {
                // Android refuses sticky broadcasts that require permissions.
                throw new SecurityException("Sticky broadcasts cannot require permissions");
            }
            mBroadcasts.addSticky(intent);
        }
        long ident = Binder.clearCallingIdentity();
        try {
            return mBroadcasts.send(intent, resolvedType, resultTo, resultCode, resultData, map,
                    requiredPermissions, serialized, uid, sender, process, null,
                    Integer.MAX_VALUE,
                    android.app.BroadcastOptions.fromBundleNullable(options));
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    @Override
    public int broadcastIntent(IApplicationThread caller, Intent intent, String resolvedType,
            IIntentReceiver resultTo, int resultCode, String resultData, Bundle map,
            String[] requiredPermissions, int appOp, Bundle options, boolean serialized,
            boolean sticky, int userId) {
        return broadcastIntentWithFeature(caller, null, intent, resolvedType, resultTo,
                resultCode, resultData, map, requiredPermissions, null, null, appOp, options,
                serialized, sticky, userId);
    }

    @Override
    public void unbroadcastIntent(IApplicationThread caller, Intent intent, int userId) {
        int uid = Binder.getCallingUid();
        boolean holds = Permissions.check(android.Manifest.permission.BROADCAST_STICKY, uid)
                == PackageManager.PERMISSION_GRANTED;
        if (!BroadcastRules.maySendSticky(uid, holds)) {
            throw new SecurityException("Permission Denial: unbroadcastIntent() from uid " + uid
                    + " requires " + android.Manifest.permission.BROADCAST_STICKY);
        }
        if (intent != null) {
            mBroadcasts.removeSticky(intent);
        }
    }

    @Override
    public void finishReceiver(IBinder who, int resultCode, String resultData, Bundle map,
            boolean abortBroadcast, int flags) {
        mBroadcasts.finish(who, resultCode, resultData, map, abortBroadcast);
    }

    /** The attached process whose thread {@code caller} is, or null. */
    private ProcessRecord senderProcess(IApplicationThread caller) {
        if (caller != null) {
            synchronized (mProcs) {
                for (ProcessRecord p : mProcs.values()) {
                    if (p.thread.asBinder() == caller.asBinder()) {
                        return p;
                    }
                }
            }
        }
        return null;
    }

    /** The broadcasts, for the alarm service and tests. */
    public Broadcasts broadcasts() {
        return mBroadcasts;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    @Override
    public void attachApplication(IApplicationThread app, long startSeq) throws RemoteException {
        int uid = Binder.getCallingUid();
        int pid = Binder.getCallingPid();
        Control.Launch l = mControl.takeLaunch(startSeq, uid);
        if (l == null) {
            // Not a process sysd started for a launch: Android kills such a
            // process; here it is refused and sysd is told.
            Slog.w(TAG, "attachApplication from pid " + pid + " uid " + uid
                    + " with unknown start sequence " + startSeq);
            Control.reply("failed android system 0 attach without a matching launch (seq "
                    + startSeq + ")");
            throw new SecurityException("unknown start sequence " + startSeq);
        }
        if (mStops.since(l.packageName, l.stops)) {
            // It was still starting when its package was stopped: sysd ends it.
            Slog.i(TAG, "process " + pid + " of " + l.packageName + " attaches after a stop");
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            ApplicationInfo ai = mPackages.applicationInfo(l.packageName, 0);
            ComponentName cn = l.background ? null : mPackages.resolve(l.packageName, l.activity);
            ActivityInfo target = cn != null ? mPackages.activityInfo(cn, 0) : null;
            // A process runs the components whose manifest entry names it
            // (ADR 0262). The main one can be started by package, without
            // knowing where the activity runs: the launch below then starts
            // that one's process.
            boolean main = ai != null && l.key.processName.equals(ai.processName);
            boolean isolated = android.os.Process.isIsolatedUid(uid);
            boolean known = isolated ? mPackages.isIsolated(l.key)
                    : main || (ai != null && mPackages.hasProcess(l.key));
            if (!known || (target == null && !l.background)) {
                String why = ai == null ? "the package cannot be read"
                        : !known ? "no component runs in the process " + l.key.processName
                        : !ai.enabled ? "the app is disabled"
                        : l.activity == null ? "it has no launcher activity"
                        : "it has no activity " + l.activity;
                Control.reply("failed " + l.packageName + " " + l.key.processName + " " + startSeq
                        + " " + why);
                startFailed(l.key, l.stops, why);
                return;
            }
            ProcessRecord proc = new ProcessRecord(l.key, main, startSeq, uid,
                    isolated ? mPackages.uid(l.packageName) : uid, pid, app);
            Control.reply("attached " + proc.run().words() + " " + startSeq);
            synchronized (mBinding) {
                mBinding.put(startSeq, proc);
            }
            mControl.runs().attached(proc.run(), startSeq);
            Optional<String> opened;
            proc.window = !l.background;
            synchronized (mProcs) {
                opened = mOpened.remove(pid);
                if (mStops.since(l.packageName, l.stops)) {
                    // Stopped just now: nothing may wait for this one.
                    synchronized (mBinding) {
                        mBinding.remove(startSeq);
                    }
                    return;
                }
                mStops.attached(pid);
                mProcs.put(proc);
            }
            mExits.attached(startSeq, l.packageName, proc.processName, pid, uid);
            app.asBinder().linkToDeath(() -> {
                // First: the state before its end is still known.
                mExits.died(startSeq, pid);
                processEnded(proc);
            }, 0);
            mSharedFeatures.update();
            app.bindApplication(proc.processName, ai,
                    null /* sdkSandboxClientAppVolumeUuid */, null /* sdkSandboxClientAppPackage */,
                    false /* isSdkInSandbox */,
                    ProviderInfoList.fromList(isolated ? new java.util.ArrayList<>()
                            : mPackages.processProviders(ai, proc.processName,
                                    PackageManager.GET_URI_PERMISSION_PATTERNS)),
                    null /* testName */, null /* profilerInfo */, null /* testArguments */,
                    null /* testWatcher */, null /* uiAutomationConnection */,
                    0 /* debugMode */, false /* enableBinderTracking */,
                    false /* trackAllocation */, false /* restrictedBackupMode */,
                    false /* persistent */,
                    // With the app's own locales, as Android's process
                    // configuration (ADR 0139).
                    mAtm.bindConfiguration(l.key, pid, !l.background),
                    CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO,
                    isolated ? servicesOfIsolated() : null,
                    mSettings.coreSettings(), Build.UNKNOWN /* buildSerial */,
                    null /* autofillOptions */, null /* contentCaptureOptions */,
                    Compat.disabledFor(ai.targetSdkVersion), new long[0], new long[0],
                    false /* logChangeChecksToStatsD */,
                    null /* serializedSystemFontMap */, mSharedMemoryFd,
                    SystemClock.elapsedRealtime(), SystemClock.uptimeMillis());
            // Launched right after the bind, as with
            // expediteActivityLaunchOnColdStart: both are one-way calls to
            // the same thread, delivered in order.
            if (l.background) {
                // No activity: a broadcast, a service or a job waits for it.
                Slog.i(TAG, "process " + pid + " of " + l.packageName + " (" + proc.processName
                        + ") attached for background work");
                if (opened != null) {
                    showIn(proc, opened.orElse(null));
                }
            } else {
                // The activity sysd started it for, or those that wait for it.
                mAtm.attached(proc, target, l.activity == null);
            }
            if (mAppServices != null) {
                mAppServices.attached(proc);
            }
            synchronized (mProcs) {
                proc.bound = true;
                mProcs.notifyAll();
            }
            mStates.changed();
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /** What an isolated process gets with its start: it may not find these itself. */
    private static java.util.Map<String, IBinder> servicesOfIsolated() {
        ArrayMap<String, IBinder> services = new ArrayMap<>();
        for (String name : new String[] {"package", "permissionmgr"}) {
            services.put(name, android.os.ServiceManager.getService(name));
        }
        return services;
    }

    /**
     * sysd gave the process {@code run}, which runs without a window, a
     * window for {@code activity} (null: the launcher activity):
     * it is launched there, once the process attached.
     */
    void windowOpened(ProcessRun run, String activity) {
        ProcessRecord p;
        synchronized (mProcs) {
            p = mProcs.run(run.key, run.pid);
            if (p == null) {
                mOpened.put(run.pid, Optional.ofNullable(activity));
                return;
            }
        }
        showIn(p, activity);
    }

    /** The process {@code pid} ended; another with its id has no window of its own yet. */
    void windowNotUsed(int pid) {
        synchronized (mProcs) {
            mOpened.remove(pid);
        }
    }

    /** Shows the activity the window is for, and those that wait for a process. */
    private void showIn(ProcessRecord p, String activity) {
        String pkg = p.packageName;
        ComponentName cn = mPackages.resolve(pkg, activity);
        ActivityInfo info = cn != null ? mPackages.activityInfo(cn, 0) : null;
        p.window = true;
        // sysd ends no process it gave a window, whatever was asked before.
        mExits.spared(p.pid);
        mAtm.windowOpened(p.run());
        if (info == null) {
            Control.reply("failed " + pkg + " " + p.processName + " " + p.seq + " " + (activity == null
                    ? "it has no launcher activity" : "it has no activity " + activity));
            mAtm.nothingToShow(p.run());
            return;
        }
        Slog.i(TAG, "process " + p.pid + " of " + pkg + " has a window for "
                + cn.flattenToShortString());
        mAtm.attached(p, info, activity == null);
    }

    /** The end of {@code proc}, which sysd and its binder both tell of: once. */
    private void processEnded(ProcessRecord proc) {
        if (proc.ended.compareAndSet(false, true)) {
            processDied(proc);
        }
    }

    private void processDied(ProcessRecord proc) {
        boolean others = false;
        synchronized (mProcs) {
            mProcs.remove(proc);
            mOpened.remove(proc.pid);
            for (ProcessRecord p : mProcs.of(proc.packageName)) {
                others |= !p.key.equals(proc.key);
            }
        }
        synchronized (mBinding) {
            mBinding.remove(proc.seq);
        }
        mControl.runs().ended(proc.pid, proc.seq);
        WindowSession.processEnded(proc.run());
        mAtm.processDied(proc.pid);
        mStates.changed();
        mProviders.processDied(proc.pid);
        mUriGrants.processDied(proc.pid);
        if (!others) {
            // What is kept for the app ends with its last process.
            mBrokerProviders.values().forEach(p -> p.appEnded(proc.appUid));
        }
        java.util.function.IntConsumer deaths = mProcessDeaths;
        if (deaths != null) {
            deaths.accept(proc.pid);
        }
        mBroadcasts.processDied(proc);
    }

    /** Where the exit records are kept (before the first process attaches). */
    public void setExitRecords(ExitRecords exits) {
        mExits = exits;
    }

    /**
     * Has sysd end the process {@code p} ({@code kill-process}); {@code why} is sysd's word for it, the rest
     * its exit record.
     */
    private void killProcess(ProcessRecord p, String why, int reason, int subReason,
            String description) {
        mExits.killing(p.pid, reason, subReason, description);
        Control.reply("kill-process " + p.run().words() + " " + why);
    }

    /**
     * Ends every process of {@code packageName}, because its enabled state
     * changed, as Android's killPackageProcesses: they count as ended at
     * once, so what follows reaches none of their receivers and waits for a
     * new process.
     */
    void endPackage(String packageName) {
        for (ProcessRecord p : processes(packageName)) {
            killProcess(p, "package-changed",
                    ApplicationExitInfo.REASON_PACKAGE_STATE_CHANGE,
                    ApplicationExitInfo.SUBREASON_UNKNOWN, "change " + packageName);
            processDied(p);
        }
    }

    /**
     * Ends the processes of {@code packageName} that only have started
     * services or are cached, as Android: a caller needs
     * KILL_BACKGROUND_PROCESSES, and KILL_ALL_BACKGROUND_PROCESSES for
     * another app than its own (else nothing happens). Its sticky services
     * come back. One with a window stays, if only a minimized one: on a PC
     * the user would see the window close.
     */
    @Override
    public void killBackgroundProcesses(String packageName, int userId) {
        int uid = Binder.getCallingUid();
        boolean all = Permissions.check(
                android.Manifest.permission.KILL_ALL_BACKGROUND_PROCESSES, uid)
                == PackageManager.PERMISSION_GRANTED;
        if (!all && Permissions.check(android.Manifest.permission.KILL_BACKGROUND_PROCESSES, uid)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("Permission Denial: killBackgroundProcesses() from pid="
                    + Binder.getCallingPid() + ", uid=" + uid + " requires "
                    + android.Manifest.permission.KILL_BACKGROUND_PROCESSES);
        }
        if (packageName == null) {
            return;
        }
        for (ProcessRecord p : processes(packageName)) {
            if (p.isolated()) {
                // Not its app's, as on Android.
                continue;
            }
            if (!all && p.uid != uid) {
                Slog.w(TAG, "uid " + uid + " may end only its own processes, not " + p);
                return;
            }
            boolean receives;
            synchronized (mProcs) {
                receives = p.receivers > 0;
            }
            if (p.window || receives || !ProcessRanking.endsOnRequest(processState(p.pid))) {
                continue;
            }
            if (mAppServices != null) {
                mAppServices.exited(p.run(), "killed");
            }
            killProcess(p, "idle", ApplicationExitInfo.REASON_USER_REQUESTED,
                    ApplicationExitInfo.SUBREASON_KILL_BACKGROUND, "kill background");
        }
    }

    /** The process state of the app process {@code pid} ({@link ProcessRanking}). */
    int processState(int pid) {
        return mStates.state(pid);
    }

    /** The importance of the app process {@code pid}, as its own target SDK sees it. */
    int importanceOf(int pid) {
        ProcessRecord proc = procOf(pid);
        ApplicationInfo ai = proc != null ? mPackages.applicationInfo(proc.packageName, 0) : null;
        return importanceOf(pid, ai != null ? ai.targetSdkVersion : 0);
    }

    private int importanceOf(int pid, int targetSdk) {
        return ActivityManager.RunningAppProcessInfo.procStateToImportanceForTargetSdk(
                processState(pid), targetSdk);
    }

    private ProcessRecord procOf(int pid) {
        synchronized (mProcs) {
            return mProcs.byPid(pid);
        }
    }

    /**
     * The caller's own process, as ProcessList.fillInProcMemInfoLOSP fills
     * it: its pid and uid, whether it has activities, its process state, the
     * importance an app of its target SDK sees, its place among the cached
     * ones and the level of its last onTrimMemory. A caller that is not an app process
     * of this system server gets {@code outState} unchanged, as Android.
     */
    @Override
    public void getMyMemoryState(ActivityManager.RunningAppProcessInfo outState) {
        Callers.enforceNotIsolated("getMyMemoryState");
        if (outState == null) {
            throw new IllegalArgumentException("outState is null");
        }
        ProcessRecord proc = procOf(Binder.getCallingPid());
        if (proc != null) {
            describe(proc, outState);
        }
    }

    private void describe(ProcessRecord proc, ActivityManager.RunningAppProcessInfo outState) {
        int pid = proc.pid;
        ApplicationInfo ai = mPackages.applicationInfo(proc.packageName, 0);
        int state = processState(pid);
        outState.pid = pid;
        outState.uid = proc.uid;
        if (mAtm.hasActivities(pid)) {
            outState.flags |= android.app.RunningAppProcessInfo.FLAG_HAS_ACTIVITIES;
        }
        outState.lastTrimLevel = mStates.trimLevel(pid);
        outState.importance = ActivityManager.RunningAppProcessInfo
                .procStateToImportanceForTargetSdk(state, ai != null ? ai.targetSdkVersion : 0);
        outState.lru = mStates.lru(pid);
        outState.importanceReasonCode =
                ActivityManager.RunningAppProcessInfo.REASON_UNKNOWN;
        outState.processState = state;
        outState.isFocused = state == ActivityManager.PROCESS_STATE_TOP;
    }

    /**
     * The caller's own processes, as Android answers an app without
     * REAL_GET_TASKS since API 21: those of its package that run, the main
     * one first, each with its process name, pid, uid and importance
     * ({@link #getMyMemoryState}). A caller that is not an app process of
     * this system server gets an empty list.
     */
    @Override
    public List<ActivityManager.RunningAppProcessInfo> getRunningAppProcesses() {
        Callers.enforceNotIsolated("getRunningAppProcesses");
        ProcessRecord proc = procOf(Binder.getCallingPid());
        List<ActivityManager.RunningAppProcessInfo> list = new java.util.ArrayList<>();
        if (proc == null) {
            return list;
        }
        for (ProcessRecord p : processes(proc.packageName)) {
            if (p.uid != proc.uid) {
                continue;
            }
            ActivityManager.RunningAppProcessInfo info =
                    new ActivityManager.RunningAppProcessInfo(
                            p.processName, p.pid, new String[] {p.packageName});
            describe(p, info);
            list.add(info);
        }
        return list;
    }

    /**
     * getRunningServices: the caller's own services, as Android answers an
     * app without REAL_GET_TASKS since API 26. Never null: apps go through
     * the list without a check to see whether their service runs.
     */
    @Override
    public List<ActivityManager.RunningServiceInfo> getServices(int maxNum, int flags) {
        Callers.enforceNotIsolated("getServices");
        return mAppServices.running(Binder.getCallingUid(), maxNum);
    }

    /**
     * One record for each of {@code pids}, as Android always answers. The
     * figures are 0, what Android gives for a process it does not report:
     * Windows does not let this process read the memory of an app's
     * (docs/plan/quality-debt.md). An app reads its own with
     * {@code Debug.getMemoryInfo} or {@code /proc/self/status}.
     */
    @Override
    public android.os.Debug.MemoryInfo[] getProcessMemoryInfo(int[] pids) {
        Callers.enforceNotIsolated("getProcessMemoryInfo");
        android.os.Debug.MemoryInfo[] infos = new android.os.Debug.MemoryInfo[pids.length];
        for (int i = 0; i < infos.length; i++) {
            infos[i] = new android.os.Debug.MemoryInfo();
        }
        return infos;
    }

    /**
     * The PC's memory, as ActivityManager.MemoryInfo describes a device's:
     * total and available physical memory from the kernel's sysinfo
     * (andruna-lx answers it from Windows' GlobalMemoryStatusEx). Below
     * the threshold, a sixteenth of the total, or when Windows itself says
     * that it is short of memory, sysd says so and cached apps end
     * ({@link ProcessStates}).
     */
    @Override
    public void getMemoryInfo(ActivityManager.MemoryInfo outInfo) {
        long page = android.system.Os.sysconf(android.system.OsConstants._SC_PAGESIZE);
        long total = android.system.Os.sysconf(android.system.OsConstants._SC_PHYS_PAGES) * page;
        long avail = android.system.Os.sysconf(android.system.OsConstants._SC_AVPHYS_PAGES) * page;
        long threshold = total / 16;
        outInfo.totalMem = total;
        outInfo.advertisedMem = total;
        outInfo.availMem = avail;
        outInfo.freeMem = avail;
        outInfo.threshold = threshold;
        outInfo.lowMemory = mStates.lowMemory() || avail < threshold;
        outInfo.hiddenAppThreshold = threshold;
        outInfo.secondaryServerThreshold = threshold;
        outInfo.visibleAppThreshold = threshold;
        outInfo.foregroundAppThreshold = threshold;
    }

    /**
     * The exits of the caller's package (another package's need DUMP),
     * newest first, as AppExitInfoTracker answers: filtered by pid when not
     * 0, at most {@code maxNum} when not 0.
     */
    @Override
    public ParceledListSlice<ApplicationExitInfo> getHistoricalProcessExitReasons(
            String packageName, int pid, int maxNum, int userId) {
        Callers.enforceNotIsolated("getHistoricalProcessExitReasons");
        if (userId == android.os.UserHandle.USER_ALL
                || userId == android.os.UserHandle.USER_CURRENT) {
            throw new IllegalArgumentException("Unsupported userId");
        }
        int uid = Binder.getCallingUid();
        String filterPackage = null;
        int filterUid = uid;
        if (packageName != null && !packageName.isEmpty()) {
            boolean own = false;
            for (Control.Pkg p : mControl.packagesForUid(uid)) {
                own |= p.name.equals(packageName);
            }
            if (!own) {
                if (Permissions.check(android.Manifest.permission.DUMP, uid)
                        != PackageManager.PERMISSION_GRANTED) {
                    throw new SecurityException("Permission Denial: "
                            + "getHistoricalProcessExitReasons from pid="
                            + Binder.getCallingPid() + ", uid=" + uid + " requires "
                            + android.Manifest.permission.DUMP);
                }
                filterUid = mPackages.uid(packageName);
            }
            filterPackage = packageName;
        }
        java.util.List<ApplicationExitInfo> out = new java.util.ArrayList<>();
        for (ExitRecords.Record r : mExits.query(filterUid, filterPackage, pid, maxNum)) {
            out.add(exitInfo(r));
        }
        return new ParceledListSlice<>(out);
    }

    private static ApplicationExitInfo exitInfo(ExitRecords.Record r) {
        ApplicationExitInfo info = new ApplicationExitInfo();
        info.setPid(r.pid);
        info.setRealUid(r.uid);
        info.setPackageUid(r.uid);
        info.setDefiningUid(r.uid);
        info.setPackageName(r.packageName);
        info.setPackageList(new String[] {r.packageName});
        info.setProcessName(r.processName);
        info.setTimestamp(r.timestamp);
        info.setImportance(r.importance);
        info.setReason(r.reason);
        info.setSubReason(r.subReason);
        info.setStatus(r.status);
        info.setDescription(r.description);
        return info;
    }

    /**
     * A process saw a binder transaction to a frozen process. Andruna never
     * freezes app processes (there is no cached-app freezer), so there is
     * nothing to unfreeze or report.
     */
    @Override
    public void frozenBinderTransactionDetected(int debugPid, int code, int flags, int err) {
    }

    /** The deprecated path of Activity.setRequestedOrientation. */
    @Override
    public void setRequestedOrientation(IBinder token, int requestedOrientation) {
        mAtm.client().setRequestedOrientation(token, requestedOrientation);
    }

    /** The attached main process of {@code packageName}, or null. */
    public ProcessRecord process(String packageName) {
        synchronized (mProcs) {
            return mProcs.main(packageName);
        }
    }

    /** Every attached process of {@code packageName}, the main one first. */
    private List<ProcessRecord> processes(String packageName) {
        synchronized (mProcs) {
            return mProcs.of(packageName);
        }
    }

    /** The attached processes and the services bound in them. */
    /** Told the pid of each app process that dies (the sensor service, ADR 0167). */
    private volatile java.util.function.IntConsumer mProcessDeaths;

    public void setProcessDeaths(java.util.function.IntConsumer deaths) {
        mProcessDeaths = deaths;
    }

    public void setAppServices(AppServices services) {
        mAppServices = services;
        services.setProcessStarter(
                (key, asked) -> ensureServiceProcess(key, "service", asked), mStops);
        services.setHost(new AppServices.Host() {
            @Override
            public void changed() {
                mStates.changed();
            }

            @Override
            public boolean lowMemory() {
                return mStates.lowMemory();
            }

            @Override
            public void notForeground(ProcessRecord p, ComponentName component) {
                crashNotForeground(p, component);
            }

            @Override
            public void cancelNotification(String packageName, int id) {
                foregroundNotification(packageName, id, null);
            }
        });
    }

    /**
     * Andruna freezes no process: a cached one ends when Windows needs its
     * memory. The answers are those of a device without the freezer.
     * BinderProxy, in this process too, asks for it to be off while it
     * counts its proxies.
     */
    @Override
    public boolean isAppFreezerSupported() {
        return false;
    }

    @Override
    public boolean isAppFreezerEnabled() {
        return false;
    }

    /** False: nothing changed. As on Android, for the system only. */
    @Override
    public boolean enableAppFreezer(boolean enable) {
        int uid = Binder.getCallingUid();
        if (uid != android.os.Process.SYSTEM_UID) {
            throw new SecurityException("Caller uid " + uid + " cannot set freezer state ");
        }
        return false;
    }

    @Override
    public void publishService(IBinder token, IBinder bindToken, IBinder service) {
        if (mAppServices != null) {
            mAppServices.published(token, bindToken, service);
        }
    }

    @Override
    public ComponentName startService(IApplicationThread caller, Intent service,
            String resolvedType, boolean requireForeground, String callingPackage,
            String callingFeatureId, int userId) throws RemoteException {
        Callers.enforceNotIsolated("startService");
        long asked = mStops.now();
        if (mStops.fromStopped(Binder.getCallingPid())) {
            return null;
        }
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        if (service != null && service.hasFileDescriptors()) {
            throw new IllegalArgumentException("File descriptors passed in Intent");
        }
        // A package and an action name a service too. The client refuses an
        // intent with neither a component nor a package; one that matches no
        // service starts nothing, which is no error.
        ComponentName cn = service == null ? null : resolveService(service, resolvedType);
        if (cn == null) {
            return null;
        }
        if (uid >= android.os.Process.FIRST_APPLICATION_UID && !requireForeground
                && refusedInBackground(cn, Binder.getCallingPid())) {
            // What ContextImpl throws its IllegalStateException for.
            Slog.w(TAG, "background start of " + cn.flattenToShortString() + " by uid " + uid
                    + " refused");
            return new ComponentName("?", "app is in background uid "
                    + mPackages.uid(cn.getPackageName()));
        }
        long ident = Binder.clearCallingIdentity();
        try {
            return startServiceAs(cn, new Intent(service).setComponent(cn), uid, "service",
                    requireForeground, uid < android.os.Process.FIRST_APPLICATION_UID
                            || inUse(callingPackage) || inUse(cn.getPackageName()), asked);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Whether {@code startService} of {@code cn} is refused because its app
     * is in the background, as ActivityManagerService's getAppStartMode
     * ({@link ServiceRules#backgroundStartRefused}): its app is idle,
     * targets API 26 or later, is not persistent and not on the system's
     * power-save allowlist (ADR 0218). A service that is started already
     * gets its intent. A caller that is not idle itself starts what it
     * wants, also in another app, where a device may refuse it.
     */
    private boolean refusedInBackground(ComponentName cn, int callingPid) {
        String pkg = cn.getPackageName();
        if (mPackages.serviceInfo(cn, 0) == null || mAppServices == null
                || mAppServices.started(cn)) {
            return false;
        }
        if (!mStates.idle(callingPid)) {
            return false;
        }
        List<ProcessRecord> procs = processes(pkg);
        boolean idle = procs.isEmpty() || (procs.stream().allMatch(p -> mStates.idle(p.pid))
                && !mBroadcasts.mayStartServices(pkg));
        ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
        return ServiceRules.backgroundStartRefused(ai != null ? ai.targetSdkVersion : 0, idle,
                persistent(ai), mPackages.onSystemPowerSaveAllowlist(pkg));
    }

    /** PackageManagerInternal.isPackagePersistent: a persistent system app. */
    private static boolean persistent(ApplicationInfo ai) {
        return ai != null && (ai.flags & ApplicationInfo.FLAG_PERSISTENT) != 0
                && (ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0;
    }

    /** As Android ends an app that promised a foreground service and did not show it. */
    private void crashNotForeground(ProcessRecord p, ComponentName component) {
        Slog.w(TAG, component.flattenToShortString() + " did not call startForeground");
        try {
            p.thread.scheduleCrash("Context.startForegroundService() did not then call "
                    + "Service.startForeground(): " + component.flattenToShortString(),
                    android.app.RemoteServiceException
                            .ForegroundServiceDidNotStartInTimeException.TYPE_ID,
                    android.app.RemoteServiceException
                            .ForegroundServiceDidNotStartInTimeException
                            .createExtrasForService(component));
        } catch (RemoteException e) {
            // It ended.
        }
    }

    /** Posts the notification of a foreground service as the app's own, or takes it away. */
    private void foregroundNotification(String pkg, int id,
            android.app.Notification notification) {
        android.app.INotificationManager nm = mNotifications;
        if (nm == null || id == 0) {
            return;
        }
        try {
            if (notification != null) {
                nm.enqueueNotificationWithTag(pkg, pkg, null, id, notification, 0);
            } else {
                nm.cancelNotificationWithTag(pkg, pkg, null, id, 0);
            }
        } catch (RemoteException e) {
            Slog.w(TAG, "foreground notification of " + pkg, e);
        }
    }

    ComponentName startServiceAs(ComponentName cn, Intent service, int callerUid,
            String reason) {
        return startServiceAs(cn, service, callerUid, reason, false, false, mStops.now());
    }

    /**
     * Starts the service {@code cn} for {@code callerUid}, checked as
     * ActiveServices does ({@link ServiceRules}); its process is started
     * through sysd when it does not run (ADR 0104); {@code inUse}: its
     * start came from an app the user uses ({@link #inUse}); {@code asked}:
     * the last stop before it ({@link PackageStops#now}). The component,
     * or null when there is no such service or its app was stopped since.
     */
    ComponentName startServiceAs(ComponentName cn, Intent service, int callerUid,
            String reason, boolean foreground, boolean inUse, long asked) {
        if (mAppServices == null) {
            return null;
        }
        android.content.pm.ServiceInfo info = mPackages.serviceInfo(cn, 0);
        if (info == null) {
            return null;
        }
        checkServiceAccess(info, callerUid);
        ComponentName r = mAppServices.start(cn, service,
                mUriGrants.needed(callerUid, cn.getPackageName(), service), foreground, inUse,
                asked);
        if (r != null) {
            ensureServiceProcess(mPackages.process(info), reason, asked);
        }
        return r;
    }

    /** Throws Android's SecurityException when {@code callerUid} may not use {@code info}. */
    private void checkServiceAccess(android.content.pm.ServiceInfo info, int callerUid) {
        int serviceUid = mPackages.uid(info.packageName);
        boolean holds = info.permission != null
                && Permissions.check(info.permission, callerUid)
                        == PackageManager.PERMISSION_GRANTED;
        ServiceRules.Access a = ServiceRules.check(callerUid, serviceUid, info.exported,
                info.permission, holds);
        if (a != ServiceRules.Access.ALLOWED) {
            throw new SecurityException(ServiceRules.denial(a,
                    info.packageName + "/" + info.name, info.permission, callerUid));
        }
    }

    /**
     * Asks sysd for the process {@code key} when it does not run, so its
     * pending services come up when it attaches; off the caller's thread,
     * as Android brings services up asynchronously.
     */
    private void ensureServiceProcess(ProcessKey key, String reason, long asked) {
        if (mAppServices.process(key) != null) {
            return;
        }
        mServiceStarts.execute(() -> {
            if (startProcess(key, reason, Broadcasts.START_TIMEOUT_MS, asked) == null) {
                int n = mAppServices.dropPending(key, asked);
                Slog.w(TAG, "the process " + key.processName + " of " + key.packageName
                        + " did not start; " + n + " pending service(s) dropped");
            }
        });
    }

    /**
     * The service an app's start, stop or bind names: its explicit component, or the
     * first service of the intent's package whose filters match (the
     * client requires one of them since API 21); null when none, or when it
     * runs without the Android Runtime, which no process of Andruna does.
     */
    private ComponentName resolveService(Intent service, String resolvedType) {
        ComponentName cn = service.getComponent();
        if (cn != null) {
            if (NativeServices.is(mPackages.serviceInfo(cn, 0))) {
                Slog.w(TAG, cn.flattenToShortString()
                        + " is a native service, which is not supported");
                return null;
            }
            return cn;
        }
        if (service.getPackage() == null) {
            return null;
        }
        java.util.List<android.content.pm.ResolveInfo> r =
                mPackages.query(service, resolvedType, 0, true, false);
        return r.isEmpty() || NativeServices.is(r.get(0).serviceInfo) ? null
                : new ComponentName(r.get(0).serviceInfo.packageName, r.get(0).serviceInfo.name);
    }

    @Override
    public int bindService(IApplicationThread caller, IBinder token, Intent service,
            String resolvedType, IServiceConnection connection, long flags,
            String callingPackage, int userId) {
        return bindServiceInstance(caller, token, service, resolvedType, connection, flags,
                null, callingPackage, userId);
    }

    /**
     * An app binds a service ({@link AppServices#bindApp}): its own or, as
     * {@link ServiceRules} allows, another package's; the service's process
     * is started through sysd when it does not run. 0 (bindService returns
     * false) when no enabled service matches, as Android answers.
     * {@code instanceName}: bindIsolatedService, each with a process of its
     * own.
     */
    @Override
    public int bindServiceInstance(IApplicationThread caller, IBinder token, Intent service,
            String resolvedType, IServiceConnection connection, long flags, String instanceName,
            String callingPackage, int userId) {
        Callers.enforceNotIsolated("bindService");
        long asked = mStops.now();
        if (mStops.fromStopped(Binder.getCallingPid())) {
            return 0;
        }
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        if (service != null && service.hasFileDescriptors()) {
            throw new IllegalArgumentException("File descriptors passed in Intent");
        }
        if (service == null || connection == null) {
            throw new IllegalArgumentException("service or connection is null");
        }
        ServiceNames.checkInstance(instanceName);
        if (instanceName != null && service.getComponent() == null) {
            throw new IllegalArgumentException("Can't use custom instance name '" + instanceName
                    + "' without expicit component in Intent");
        }
        ComponentName cn = resolveService(service, resolvedType);
        if (cn == null || mAppServices == null) {
            return 0;
        }
        int pid = Binder.getCallingPid();
        long ident = Binder.clearCallingIdentity();
        try {
            android.content.pm.ServiceInfo info = mPackages.serviceInfo(cn, 0);
            if (info == null) {
                return 0;
            }
            checkServiceAccess(info, uid);
            if (instanceName != null && !Packages.isolated(info)) {
                throw new IllegalArgumentException("Can't use instance name '" + instanceName
                        + "' with non-isolated non-sdk sandbox service '"
                        + cn.flattenToShortString() + "'");
            }
            int r = mAppServices.bindApp(cn, instanceName, service, connection, flags, uid, pid,
                    callingPackage, asked);
            if (r != 0 && (flags & android.content.Context.BIND_AUTO_CREATE) != 0) {
                ensureServiceProcess(mPackages.process(info, instanceName), "service", asked);
            }
            return r;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Binds the text to speech engine {@code service} finds, for an app's
     * session with it (ADR 0239): the system binds it on Android too, so the
     * app needs no access of its own to the service. The app's call is
     * oneway and names no process, so the binding is its uid's until the
     * session, which watches the app's callback, unbinds it.
     */
    boolean bindSpeechEngine(Intent service, IServiceConnection connection, int uid,
            String packageName) {
        List<android.content.pm.ResolveInfo> found = mPackages.query(service, null, 0, true,
                false);
        if (found.isEmpty() || mAppServices == null) {
            return false;
        }
        ComponentName cn = found.get(0).getComponentInfo().getComponentName();
        long asked = mStops.now();
        long ident = Binder.clearCallingIdentity();
        try {
            if (mAppServices.bindApp(cn, service, connection,
                    android.content.Context.BIND_AUTO_CREATE
                            | android.content.Context.BIND_FOREGROUND_SERVICE,
                    uid, 0, packageName, asked) == 0) {
                return false;
            }
            ensureServiceProcess(mPackages.process(found.get(0).serviceInfo), "service",
                    asked);
            return true;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Binds {@code service}, whose package's record says it is there for
     * {@code action}, for the system itself: an account authenticator (ADR
     * 0245) or a sync adapter (ADR 0246). It takes no permission check, as
     * the system's own bindings on Android.
     */
    boolean bindForSystem(ComponentName service, String action, IServiceConnection connection) {
        long asked = mStops.now();
        android.content.pm.ServiceInfo info = mPackages.serviceInfo(service, 0);
        if (info == null || mAppServices == null || mAppServices.bindApp(service,
                new Intent(action).setComponent(service), connection,
                android.content.Context.BIND_AUTO_CREATE, android.os.Process.SYSTEM_UID,
                android.os.Process.myPid(), Packages.FRAMEWORK, asked) == 0) {
            return false;
        }
        ensureServiceProcess(mPackages.process(info), "service", asked);
        return true;
    }

    /**
     * Ends the process of {@code service}, which does not answer the system
     * (ADR 0282). What its app bound or started comes back as after a crash.
     */
    void endUnanswering(ComponentName service) {
        android.content.pm.ServiceInfo info = mPackages.serviceInfo(service, 0);
        if (info == null || mAppServices == null) {
            return;
        }
        ProcessRecord p = mAppServices.process(mPackages.process(info));
        if (p != null) {
            mAppServices.exited(p.run(), "killed");
            killProcess(p, "idle", ApplicationExitInfo.REASON_OTHER,
                    ExitRecords.SUBREASON_UNKNOWN, "a service does not answer");
        }
    }

    /**
     * Binds the speech recogniser {@code service} for the app {@code uid}
     * that asks (ADR 0285): it may use the microphone while that app may.
     * What that app may bind was checked.
     */
    boolean bindRecognizer(ComponentName service, String action, IServiceConnection connection,
            int uid, String packageName) {
        long asked = mStops.now();
        android.content.pm.ServiceInfo info = mPackages.serviceInfo(service, 0);
        // Without a pid: a one-way call does not tell which process asks.
        if (info == null || mAppServices == null || mAppServices.bindApp(service,
                new Intent(action).setComponent(service), connection,
                android.content.Context.BIND_AUTO_CREATE
                        | android.content.Context.BIND_INCLUDE_CAPABILITIES,
                uid, 0, packageName, asked) == 0) {
            return false;
        }
        ensureServiceProcess(mPackages.process(info), "service", asked);
        return true;
    }

    void unbindForSystem(IServiceConnection connection) {
        if (mAppServices != null) {
            mAppServices.unbindApp(connection, android.os.Process.SYSTEM_UID);
        }
    }

    void unbindSpeechEngine(IServiceConnection connection, int uid) {
        if (mAppServices != null) {
            mAppServices.unbindApp(connection, uid);
        }
    }

    @Override
    public boolean unbindService(IServiceConnection connection) {
        return connection != null && mAppServices != null
                && mAppServices.unbindApp(connection, Binder.getCallingUid());
    }

    @Override
    public int stopService(IApplicationThread caller, Intent service, String resolvedType,
            int userId) {
        Callers.enforceNotIsolated("stopService");
        ComponentName cn = service == null ? null : resolveService(service, resolvedType);
        if (cn == null || mAppServices == null) {
            return 0;
        }
        int uid = Binder.getCallingUid();
        long ident = Binder.clearCallingIdentity();
        try {
            android.content.pm.ServiceInfo info = mPackages.serviceInfo(cn, 0);
            if (info == null) {
                return 0;
            }
            checkServiceAccess(info, uid);
            return mAppServices.stop(cn);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    @Override
    public boolean stopServiceToken(ComponentName className, IBinder token, int startId) {
        return mAppServices != null && mAppServices.stopToken(className, token, startId);
    }

    @Override
    public void setServiceForeground(ComponentName className, IBinder token, int id,
            android.app.Notification notification, int flags, int foregroundServiceType) {
        android.content.pm.ServiceInfo info = mAppServices == null ? null
                : mAppServices.infoOf(className, token);
        if (info == null) {
            return;
        }
        String pkg = className.getPackageName();
        if (id == 0) {
            // Service.stopForeground; LEGACY is stopForeground(false).
            int shown = mAppServices.stopForeground(className, token);
            if (shown != 0 && (flags & android.app.Service.STOP_FOREGROUND_REMOVE) != 0) {
                foregroundNotification(pkg, shown, null);
            }
            return;
        }
        if (notification == null) {
            throw new IllegalArgumentException("null notification");
        }
        int target = targetSdk(pkg);
        int uid = Binder.getCallingUid();
        if (target >= Build.VERSION_CODES.P && Permissions.check(
                android.Manifest.permission.FOREGROUND_SERVICE, uid)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("Permission Denial: startForeground from pid="
                    + Binder.getCallingPid() + ", uid=" + uid + " requires "
                    + android.Manifest.permission.FOREGROUND_SERVICE);
        }
        int declared = info.getForegroundServiceType();
        int type = ServiceRules.foregroundType(foregroundServiceType, declared);
        if (type == ServiceRules.BAD_TYPE) {
            throw new IllegalArgumentException(String.format(
                    "foregroundServiceType 0x%08X is not a subset of foregroundServiceType "
                            + "attribute 0x%08X in service element of manifest file",
                    foregroundServiceType, declared));
        }
        if (type == 0 && target >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            throw new android.app.MissingForegroundServiceTypeException(
                    "Starting FGS without a type  callerApp=" + pkg + " targetSDK=" + target);
        }
        boolean inUse = mAppServices.startedInUse(className, token, inUse(pkg));
        String denial = ServiceRules.foregroundTypeDenial(type, target, pkg,
                p -> Permissions.check(p, uid) == PackageManager.PERMISSION_GRANTED, inUse);
        if (denial != null) {
            throw new SecurityException(denial);
        }
        mAppServices.setForeground(className, token, id, type);
        foregroundNotification(pkg, id, notification);
    }

    @Override
    public int getForegroundServiceType(ComponentName className, IBinder token) {
        return mAppServices != null ? mAppServices.foregroundType(className, token) : 0;
    }

    /** The notification service, for foreground services' notifications. */
    public void setNotifications(android.app.INotificationManager notifications) {
        mNotifications = notifications;
    }

    @Override
    public void serviceDoneExecuting(IBinder token, int type, int startId, int res) {
        // There is no ANR timer to stop; what onStartCommand returned says
        // whether the service comes back after its process ended.
        if (mAppServices == null) {
            return;
        }
        if (type == android.app.ActivityThread.SERVICE_DONE_EXECUTING_START) {
            mAppServices.startDone(token, startId, res);
        } else if (type == android.app.ActivityThread.SERVICE_DONE_EXECUTING_STOP) {
            mAppServices.stopDone(token);
        }
    }

    @Override
    public void unbindFinished(IBinder token, IBinder bindToken) {
        if (mAppServices != null) {
            mAppServices.unbindFinished(token, bindToken);
        }
    }

    private volatile java.util.function.Consumer<String> mAppCreated = pkg -> {};

    /** {@code l} hears of a package whose application was created. */
    void setAppCreatedListener(java.util.function.Consumer<String> l) {
        mAppCreated = l;
    }

    @Override
    public void finishAttachApplication(long startSeq, long timestampApplicationOnCreateNs) {
        // ActivityThread calls this after Application.onCreate returned
        // (handleBindApplication); sysd logs it as application_created.
        int pid = Binder.getCallingPid();
        ProcessRecord p;
        synchronized (mBinding) {
            p = mBinding.get(startSeq);
            if (p == null || p.pid != pid) {
                Slog.w(TAG, "pid " + pid + " is not the process of start sequence " + startSeq);
                return;
            }
            mBinding.remove(startSeq);
        }
        Slog.i(TAG, "application of start sequence " + startSeq + " created");
        Control.reply("created " + p.run().words() + " " + startSeq);
        mAppCreated.accept(p.packageName);
    }

    @Override
    public ContentProviderHolder getContentProvider(IApplicationThread caller,
            String callingPackage, String name, int userId, boolean stable) {
        Callers.enforceNotIsolated("getContentProvider");
        if (SettingsProvider.AUTHORITY.equals(name)) {
            return mSettings.holder();
        }
        SystemProvider p = mBrokerProviders.get(name);
        if (p != null) {
            return p.holder();
        }
        int uid = Binder.getCallingUid();
        int pid = Binder.getCallingPid();
        long ident = Binder.clearCallingIdentity();
        try {
            return mProviders.connect(name, uid, pid, callingPackage, stable);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * The MIME type of an address for an app that may not open its provider
     * (ContentResolver.getType, which startActivity calls for an intent
     * with such an address and no type): the provider is asked what it
     * tells anybody ({@code ContentProvider.getTypeAnonymous}). The caller's
     * thread waits for the answer, so there always is one.
     */
    @Override
    public void getMimeTypeFilterAsync(android.net.Uri uri, int userId,
            android.os.RemoteCallback resultCallback) {
        // Here, with the caller's uid: the provider is asked as the system.
        // The answer to an isolated process, which waits, is that there is none.
        if (android.os.Process.isIsolated(Binder.getCallingUid())) {
            Slog.w(TAG, "Isolated process not allowed to call getMimeTypeFilterAsync");
            resultCallback.sendResult(Bundle.EMPTY);
            return;
        }
        android.net.Uri address = android.content.ContentProvider.getUriWithoutUserId(uri);
        mServiceStarts.execute(() -> {
            try {
                ContentProviderHolder h = getContentProvider(null, Packages.FRAMEWORK,
                        address.getAuthority(), userId, false);
                if (h != null && h.provider != null) {
                    h.provider.getTypeAnonymousAsync(address, resultCallback);
                    return;
                }
            } catch (RemoteException | RuntimeException e) {
                Slog.w(TAG, "the type of " + address.toSafeString() + " is not known: " + e);
            }
            resultCallback.sendResult(Bundle.EMPTY);
        });
    }

    @Override
    public void publishContentProviders(IApplicationThread caller,
            List<ContentProviderHolder> providers) {
        mProviders.publish(providers, Binder.getCallingUid(), Binder.getCallingPid());
    }

    @Override
    public boolean refContentProvider(IBinder connection, int stableDelta, int unstableDelta) {
        // The system server's own providers have none: they live as long as
        // it does.
        return connection == null || mProviders.ref(Binder.getCallingPid(), connection,
                stableDelta, unstableDelta);
    }

    @Override
    public void removeContentProvider(IBinder connection, boolean stable) {
        if (connection != null) {
            // One way: the calling process is not known (0).
            mProviders.ref(0, connection, stable ? -1 : 0, stable ? 0 : -1);
        }
    }

    @Override
    public int checkPermission(String permission, int pid, int uid) {
        return Permissions.check(permission, uid);
    }

    private static int result(boolean granted) {
        return granted ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
    }

    /**
     * Whether the address was granted to {@code uid} (ADR 0196); a provider
     * asks it about a caller its permissions do not let in.
     */
    @Override
    public int checkUriPermission(android.net.Uri uri, int pid, int uid, int mode, int userId,
            IBinder callerToken) {
        return result(mUriGrants.check(uri, uid, mode));
    }

    @Override
    public int[] checkUriPermissions(List<android.net.Uri> uris, int pid, int uid, int mode,
            int userId, IBinder callerToken) {
        int[] r = new int[uris.size()];
        for (int i = 0; i < r.length; i++) {
            r[i] = result(mUriGrants.check(
                    android.content.ContentProvider.getUriWithoutUserId(uris.get(i)), uid, mode));
        }
        return r;
    }

    @Override
    public int checkContentUriPermissionFull(android.net.Uri uri, int pid, int uid, int mode,
            int userId) {
        return result(mUriGrants.checkFull(uri, uid, mode));
    }

    @Override
    public void grantUriPermission(IApplicationThread caller, String targetPkg,
            android.net.Uri uri, int mode, int userId) {
        Callers.enforceNotIsolated("grantUriPermission");
        mUriGrants.grant(Binder.getCallingUid(), targetPkg, uri, mode);
    }

    @Override
    public void revokeUriPermission(IApplicationThread caller, String targetPkg,
            android.net.Uri uri, int mode, int userId) {
        Callers.enforceNotIsolated("revokeUriPermission");
        mUriGrants.revoke(Binder.getCallingUid(), targetPkg, uri, mode);
    }

    @Override
    public int checkPermissionForDevice(String permission, int pid, int uid, int deviceId) {
        // One device (the default device): the same answer.
        return Permissions.check(permission, uid);
    }

    @Override
    public void handleApplicationCrash(IBinder app,
            ApplicationErrorReport.ParcelableCrashInfo crashInfo) {
        // Android's system server shows the crash dialog and kills the
        // process; the app's KillApplicationHandler ends it after this call
        // returns, and sysd reports the exit.
        int pid = Binder.getCallingPid();
        Slog.e(TAG, "crash of pid " + pid + ": "
                // The message can hold what the user wrote.
                + (crashInfo != null ? crashInfo.exceptionClassName : ""));
        // Its exit record says crash (the process ends after this call);
        // its importance is the one it had while running.
        mExits.crashed(pid);
    }

    @Override
    public boolean handleApplicationWtf(IBinder app, String tag, boolean system,
            ApplicationErrorReport.ParcelableCrashInfo crashInfo, int immediateCallerPid) {
        Slog.w(TAG, "wtf from pid " + Binder.getCallingPid() + " (" + tag + "): "
                + (crashInfo != null ? crashInfo.exceptionClassName : ""));
        // Not fatal (Android's default unless the debug setting says so).
        return false;
    }

    @Override
    public int getCurrentUserId() {
        return Packages.USER;
    }

    /** The one user runs, unlocked, while Andruna does ({@link UserManagerService}). */
    @Override
    public boolean isUserRunning(int userId, int flags) {
        return userId == Packages.USER && (flags & ActivityManager.FLAG_AND_LOCKED) == 0;
    }

    @Override
    public void setRenderThread(int tid) {
        // Scheduling priority of the render thread: Windows schedules it.
    }
}
