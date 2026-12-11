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
import android.content.pm.SystemFeaturesCache;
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
 * unbindFinished: {@link AppServices}); getMyMemoryState (the process
 * state from its activities and services); getHistoricalProcessExitReasons
 * ({@link ExitRecords}); setRequestedOrientation;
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
    private final FileDescriptor mSharedMemoryFd;
    /** Bound applications by start sequence, until finishAttachApplication. */
    private final ArrayMap<Long, String> mBinding = new ArrayMap<>();
    /** The providers of app processes, and who gets them (ADR 0196). */
    private final Providers mProviders;
    private final UriGrants mUriGrants;
    private final IntentSenders mIntentSenders = new IntentSenders();
    /** The attached app processes, by package (one process per package). */
    private final Map<String, Broadcasts.Proc> mProcs = new HashMap<>();
    /**
     * The attached processes that were sent bindApplication, by package:
     * calls for receivers and services may follow (one-way calls to the
     * same thread are delivered in order).
     */
    private final Map<String, Broadcasts.Proc> mBound = new HashMap<>();
    /** Packages whose process sysd was asked to start without a window. */
    private final java.util.Set<String> mStarting = new java.util.HashSet<>();
    /** How many starts of each package's process failed; with mBound held. */
    private final Map<String, Integer> mStartFailures = new HashMap<>();
    /** Waits for the processes of services that are brought up. */
    private final java.util.concurrent.ExecutorService mServiceStarts =
            java.util.concurrent.Executors.newCachedThreadPool(r -> {
                Thread t = new Thread(r, "service-starts");
                t.setDaemon(true);
                return t;
            });
    /** The processes sysd started for background work (ADR 0104). */
    private final BackgroundProcesses mBackground = new BackgroundProcesses(
            new BackgroundProcesses.Host() {
                @Override
                public boolean otherWork(String packageName, int pid) {
                    return services(pid) || mProviders.inUse(pid, p -> working(p));
                }

                @Override
                public void stop(String packageName, int pid) {
                    Slog.i(TAG, "background process " + pid + " of " + packageName
                            + " is idle; stopping it");
                    long idle = BackgroundProcesses.IDLE_STOP_MS / 1000;
                    killProcess(packageName, pid, "idle", ApplicationExitInfo.REASON_OTHER,
                            ExitRecords.SUBREASON_TRIM_EMPTY, "empty for " + idle + "s");
                }
            }, BackgroundProcesses.IDLE_STOP_MS);
    private final Broadcasts mBroadcasts;

    private boolean services(int pid) {
        return mAppServices != null && mAppServices.hasServices(pid);
    }

    /** Whether the process has a window or background work of its own. */
    private boolean working(int pid) {
        if (services(pid)) {
            return true;
        }
        synchronized (mProcs) {
            for (Broadcasts.Proc p : mProcs.values()) {
                if (p.pid == pid) {
                    return mBackground.busy(p.packageName) != 0;
                }
            }
        }
        return false;
    }

    /**
     * Activity intents of pending intents waiting for their package's
     * process, which sysd starts (ADR 0104), by package.
     */
    private final Map<String, PendingStart> mPendingStarts = new HashMap<>();
    private AppServices mAppServices;
    /** Why app processes ended; in memory only until {@link #setExitRecords}. */
    private volatile ExitRecords mExits = new ExitRecords(null, this::importanceOf);
    private volatile android.app.INotificationManager mNotifications;

    public ActivityManagerService(Control control, Packages packages,
            ActivityTaskManagerService atm, SettingsProvider settings, UriGrants uriGrants) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mPackages = packages;
        mAtm = atm;
        // Without its window it is a process for background work: it ends
        // when it has none, and a start of the app replaces it.
        atm.setEmptyProcesses(mBackground::started);
        mSettings = settings;
        mUriGrants = uriGrants;
        mProviders = new Providers(packages, uriGrants, (pkg, timeoutMs) ->
                startProcess(pkg, "provider", timeoutMs) != null);
        mBroadcasts = new Broadcasts(packages, new Broadcasts.Processes() {
            @Override
            public Broadcasts.Proc running(String packageName) {
                synchronized (mProcs) {
                    return mProcs.get(packageName);
                }
            }

            @Override
            public java.util.List<Broadcasts.Proc> all() {
                synchronized (mProcs) {
                    return new java.util.ArrayList<>(mProcs.values());
                }
            }

            @Override
            public Broadcasts.Proc bound(String packageName) {
                synchronized (mBound) {
                    return mBound.get(packageName);
                }
            }

            @Override
            public Broadcasts.Proc start(String packageName, String reason, long timeoutMs) {
                return startProcess(packageName, reason, timeoutMs);
            }

            @Override
            public void work(String packageName, boolean begins) {
                if (begins) {
                    mBackground.begin(packageName);
                } else {
                    mBackground.end(packageName);
                }
            }
        });
        mIntentSenders.setTargets(new IntentSenders.Targets() {
            @Override
            public int broadcast(IntentSenders.Sender s, Intent intent, String resolvedType,
                    IIntentReceiver resultTo, String requiredPermission) {
                return mBroadcasts.send(intent, resolvedType, resultTo, 0, null, null,
                        requiredPermission != null ? new String[] {requiredPermission} : null,
                        false, s.uid, s.packageName);
            }

            @Override
            public int startActivity(IntentSenders.Sender s, Intent intent) {
                return startPendingActivity(s.packageName, intent);
            }

            @Override
            public int startService(IntentSenders.Sender s, Intent intent) {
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
                            "service") != null ? ActivityManager.START_SUCCESS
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
        shm.writeSystemFeaturesCache(
                new SystemFeaturesCache(SystemFeatures.declared()).getSdkFeatureVersions());
        try {
            mSharedMemoryFd = shm.getReadOnlyFileDescriptor();
        } catch (IOException e) {
            throw new RuntimeException("cannot share the application shared memory", e);
        }
    }

    public Coverage coverage() {
        return mCoverage;
    }

    /** Serves {@code p} for its authority. */
    public void addProvider(SystemProvider p) {
        mBrokerProviders.put(p.authority(), p);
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
        long ident = Binder.clearCallingIdentity();
        try {
            return s.dispatch(code, intent, resolvedType, finishedReceiver, requiredPermission);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Starts the activity of a pending intent: in its package's running
     * process, or through sysd's start path, which starts the process; the
     * activity then gets this intent when the process attaches (ADR 0104).
     */
    int startPendingActivity(String creator, Intent intent) {
        String pkg = intent.getComponent() != null ? intent.getComponent().getPackageName()
                : intent.getPackage() != null ? intent.getPackage() : creator;
        ActivityInfo info = mPackages.resolveActivity(pkg, intent);
        ComponentName cn = info != null ? new ComponentName(info.packageName, info.name) : null;
        if (info == null) {
            Slog.w(TAG, "pending intent " + Links.describe(intent) + " of " + creator
                    + ": no activity");
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        UriGrants.Needed grants;
        try {
            grants = mUriGrants.needed(mPackages.uid(creator), info.packageName, intent);
        } catch (SecurityException e) {
            Slog.w(TAG, "start of " + cn.flattenToShortString() + " by " + creator + ": "
                    + e.getMessage());
            return ActivityManager.START_PERMISSION_DENIED;
        }
        if (!deliver(info, intent, grants)) {
            Control.reply("start " + pkg + " " + cn.getClassName());
        }
        return ActivityManager.START_SUCCESS;
    }

    /** An intent for a package's process that has to start, and the addresses it is granted. */
    private static final class PendingStart {
        final Intent intent;
        final UriGrants.Needed grants;
        final long keptAt = SystemClock.elapsedRealtime();

        PendingStart(Intent intent, UriGrants.Needed grants) {
            this.intent = intent;
            this.grants = grants;
        }
    }

    /** After this long the start it was kept for failed. */
    private static final long PENDING_START_MS = 60_000;
    /** How long a process that attached may take until it is bound. */
    private static final long BIND_WAIT_MS = 10_000;

    /**
     * Gives {@code intent} to the activity {@code info}: at once when its
     * package's process runs with a window (true), else it is kept for the
     * process that has to start (false), which gets it when it attaches.
     * {@code grants} are the addresses the intent gives it, or null.
     */
    boolean deliver(ActivityInfo info, Intent intent, UriGrants.Needed grants) {
        String pkg = info.packageName;
        PendingStart kept = new PendingStart(
                new Intent(intent).setComponent(new ComponentName(pkg, info.name)), grants);
        Broadcasts.Proc p;
        // attachApplication makes the process known before it takes what is
        // kept, so one of the two sees the other.
        synchronized (mPendingStarts) {
            synchronized (mProcs) {
                p = mProcs.get(pkg);
            }
            if (p != null && mBackground.isBackground(pkg)) {
                // A process sysd started without a window cannot show an
                // activity: sysd starts the package again with its window.
                p = null;
            }
            if (p == null) {
                mPendingStarts.put(pkg, kept);
                return false;
            }
        }
        if (bound(p) && mAtm.startPending(p.app, info, p.pid, p.uid, intent, grants)) {
            return true;
        }
        Slog.i(TAG, "the process of " + pkg + " ends: its next one gets the intent");
        synchronized (mPendingStarts) {
            mPendingStarts.put(pkg, kept);
        }
        return false;
    }

    /** Waits until {@code p}, which attached, is bound; false when it is not. */
    private boolean bound(Broadcasts.Proc p) {
        long end = SystemClock.elapsedRealtime() + BIND_WAIT_MS;
        synchronized (mBound) {
            while (mBound.get(p.packageName) != p) {
                long left = end - SystemClock.elapsedRealtime();
                synchronized (mProcs) {
                    if (left <= 0 || mProcs.get(p.packageName) != p) {
                        return false;
                    }
                }
                try {
                    mBound.wait(Math.min(left, 100));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return false;
                }
            }
        }
        return true;
    }

    /**
     * The process of {@code pkg}, bound and ready for receivers and
     * services: the running one, else one sysd starts without a window for
     * {@code reason} ({@code start-process}, ADR 0104), waiting at most
     * {@code timeoutMs} for it to attach. Null when it did not come; at once
     * when sysd refuses the start or the process ends before it attaches
     * ({@link #startFailed}).
     */
    Broadcasts.Proc startProcess(String pkg, String reason, long timeoutMs) {
        long end = System.currentTimeMillis() + timeoutMs;
        synchronized (mBound) {
            Broadcasts.Proc p = mBound.get(pkg);
            if (p != null) {
                return p;
            }
            int failures = mStartFailures.getOrDefault(pkg, 0);
            if (mStarting.add(pkg)) {
                Slog.i(TAG, "starting the process of " + pkg + " for a " + reason);
                Control.reply("start-process " + pkg + " " + reason);
            }
            try {
                while ((p = mBound.get(pkg)) == null) {
                    if (mStartFailures.getOrDefault(pkg, 0) != failures) {
                        return null;
                    }
                    long left = end - System.currentTimeMillis();
                    if (left <= 0) {
                        Slog.w(TAG, "the process of " + pkg + " did not start in " + timeoutMs
                                + " ms");
                        Missing.count(android.os.Process.SYSTEM_UID,
                                NAME + ".startProcess.timeout");
                        return null;
                    }
                    mBound.wait(left);
                }
                return p;
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return null;
            } finally {
                mStarting.remove(pkg);
            }
        }
    }

    /**
     * The process of {@code pkg} that was asked for does not come:
     * {@code start-failed} from sysd, or it ended before it attached. Who
     * waits for it goes on now, and an activity that waited for it is
     * forgotten.
     */
    void startFailed(String pkg, String reason) {
        Slog.w(TAG, "the process of " + pkg + " did not start: " + reason);
        synchronized (mPendingStarts) {
            mPendingStarts.remove(pkg);
        }
        synchronized (mBound) {
            mStartFailures.merge(pkg, 1, Integer::sum);
            mBound.notifyAll();
        }
    }

    /**
     * sysd's {@code process-exit}: what {@code cause} means for the
     * services of the process; {@code attached} is false for one that ended
     * before it attached.
     */
    void processExited(String pkg, int pid, String cause, boolean attached) {
        if (!attached) {
            if (cause.equals("replaced")) {
                // One with a window is started in its place.
                return;
            }
            startFailed(pkg, "it ended before it attached (" + cause + ")");
        } else if (mAppServices != null) {
            mAppServices.exited(pkg, pid, cause);
        }
    }

    /** The processes sysd started for background work (services and jobs use it). */
    BackgroundProcesses backgroundProcesses() {
        return mBackground;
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
     * goes out with the new ProxyInfo, as on Android.
     */
    public void proxyChanged(android.net.ProxyInfo info) {
        java.util.List<IApplicationThread> apps = new java.util.ArrayList<>();
        synchronized (mProcs) {
            for (Broadcasts.Proc p : mProcs.values()) {
                apps.add(p.app);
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
        sendSystemBroadcast(i);
    }

    /**
     * The system locales changed (ADR 0139): every process gets the new
     * global configuration, its activities are brought to it, and
     * ACTION_LOCALE_CHANGED goes out, as Android's
     * ActivityTaskManagerService.updateGlobalConfigurationLocked does.
     */
    public void systemLocalesChanged() {
        java.util.List<Broadcasts.Proc> procs;
        synchronized (mProcs) {
            procs = new java.util.ArrayList<>(mProcs.values());
        }
        for (Broadcasts.Proc p : procs) {
            mAtm.updateProcessConfiguration(p.app, LocaleManagerService.globalConfiguration(
                    mControl.displayFor(p.packageName), p.packageName));
            mAtm.onAppLocalesChanged(p.packageName);
        }
        Intent i = new Intent(Intent.ACTION_LOCALE_CHANGED);
        i.addFlags(Intent.FLAG_RECEIVER_REPLACE_PENDING | Intent.FLAG_RECEIVER_FOREGROUND);
        sendSystemBroadcast(i);
    }

    /**
     * CONNECTIVITY_ACTION (ADR 0188): sticky, and to manifest receivers
     * only of apps that target API 23 or lower, as Android's
     * ConnectivityService sends it.
     */
    public void sendConnectivityBroadcast(Intent intent) {
        mBroadcasts.addSticky(intent);
        mBroadcasts.send(intent, null, null, 0, null, null, null, false,
                android.os.Process.SYSTEM_UID, "android", null, android.os.Build.VERSION_CODES.M,
                null);
    }

    public void sendSystemBroadcast(Intent intent) {
        mBroadcasts.send(intent, null, null, 0, null, null, null, false,
                android.os.Process.SYSTEM_UID, "android");
    }

    private Broadcasts.Proc procOf(IApplicationThread caller, String callerPackage, int uid) {
        synchronized (mProcs) {
            for (Broadcasts.Proc p : mProcs.values()) {
                if (caller != null && p.app.asBinder() == caller.asBinder()) {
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
        int uid = Binder.getCallingUid();
        String sender = senderPackage(caller, uid);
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
                    requiredPermissions, serialized, uid, sender, null, Integer.MAX_VALUE,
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

    private String senderPackage(IApplicationThread caller, int uid) {
        if (caller != null) {
            synchronized (mProcs) {
                for (Broadcasts.Proc p : mProcs.values()) {
                    if (p.app.asBinder() == caller.asBinder()) {
                        return p.packageName;
                    }
                }
            }
        }
        return uid < android.os.Process.FIRST_APPLICATION_UID ? Packages.FRAMEWORK : null;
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
            Control.reply("failed android attach without a matching launch (seq " + startSeq
                    + ")");
            throw new SecurityException("unknown start sequence " + startSeq);
        }
        long ident = Binder.clearCallingIdentity();
        try {
            ApplicationInfo ai = mPackages.applicationInfo(l.packageName, 0);
            ComponentName cn = l.background ? null : mPackages.resolve(l.packageName, l.activity);
            ActivityInfo target = cn != null ? mPackages.activityInfo(cn, 0) : null;
            if (ai == null || (target == null && !l.background)) {
                String why = ai == null ? "the package cannot be read"
                        : !ai.enabled ? "the app is disabled"
                        : l.activity == null ? "it has no launcher activity"
                        : "it has no activity " + l.activity;
                Control.reply("failed " + l.packageName + " " + why);
                startFailed(l.packageName, why);
                return;
            }
            Control.reply("attached " + l.packageName + " " + pid + " " + startSeq);
            synchronized (mBinding) {
                mBinding.put(startSeq, l.packageName);
            }
            Broadcasts.Proc proc = new Broadcasts.Proc(l.packageName, app, pid, uid);
            synchronized (mProcs) {
                mProcs.put(l.packageName, proc);
            }
            mExits.attached(startSeq, l.packageName, ai.processName, pid, uid);
            app.asBinder().linkToDeath(() -> {
                // First: the state before its end is still known.
                mExits.died(startSeq, pid);
                processDied(proc);
            }, 0);
            PendingStart kept;
            synchronized (mPendingStarts) {
                kept = l.background ? null : mPendingStarts.remove(l.packageName);
            }
            PendingStart started = kept != null
                    && SystemClock.elapsedRealtime() - kept.keptAt < PENDING_START_MS
                            ? kept : null;
            if (l.background) {
                // Idle until a receiver, a service or a job runs in it.
                mBackground.started(l.packageName, pid);
            }
            app.bindApplication(ai.processName, ai,
                    null /* sdkSandboxClientAppVolumeUuid */, null /* sdkSandboxClientAppPackage */,
                    false /* isSdkInSandbox */,
                    ProviderInfoList.fromList(mPackages.processProviders(ai,
                            PackageManager.GET_URI_PERMISSION_PATTERNS)),
                    null /* testName */, null /* profilerInfo */, null /* testArguments */,
                    null /* testWatcher */, null /* uiAutomationConnection */,
                    0 /* debugMode */, false /* enableBinderTracking */,
                    false /* trackAllocation */, false /* restrictedBackupMode */,
                    false /* persistent */,
                    // With the app's own locales, as Android's process
                    // configuration (ADR 0139).
                    LocaleManagerService.globalConfiguration(
                            mControl.displayFor(l.packageName), l.packageName),
                    CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO, null /* services */,
                    new Bundle() /* coreSettings */, Build.UNKNOWN /* buildSerial */,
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
                Slog.i(TAG, "process " + pid + " of " + l.packageName
                        + " attached for background work");
            } else if (started != null && started.intent.getComponent().equals(
                    new ComponentName(target.packageName, target.name))) {
                mAtm.startPending(app, target, pid, uid, started.intent,
                        started.grants);
            } else {
                mAtm.launch(app, target, pid, uid);
                // The app was starting already when the intent came.
                ActivityInfo over = started != null
                        ? mPackages.activityInfo(started.intent.getComponent(), 0) : null;
                if (over != null) {
                    mAtm.startPending(app, over, pid, uid, started.intent, started.grants);
                }
            }
            if (mAppServices != null) {
                mAppServices.attached(l.packageName, uid, pid, app);
            }
            synchronized (mBound) {
                mBound.put(l.packageName, proc);
                mBound.notifyAll();
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    private void processDied(Broadcasts.Proc proc) {
        synchronized (mProcs) {
            mProcs.remove(proc.packageName, proc);
        }
        synchronized (mBound) {
            mBound.remove(proc.packageName, proc);
        }
        mBackground.died(proc.packageName, proc.pid);
        mAtm.processDied(proc.pid);
        mProviders.processDied(proc.pid);
        mUriGrants.processDied(proc.pid);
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
     * Has sysd end the process {@code pid} of {@code packageName}
     * ({@code kill-process}); {@code why} is sysd's word for it, the rest
     * its exit record.
     */
    private void killProcess(String packageName, int pid, String why, int reason, int subReason,
            String description) {
        mExits.killing(pid, reason, subReason, description);
        Control.reply("kill-process " + packageName + " " + pid + " " + why);
    }

    /**
     * Ends the process of {@code packageName}, if one runs, because its
     * enabled state changed, as Android's killPackageProcesses: it counts
     * as ended at once, so what follows reaches none of its receivers and
     * waits for a new process.
     */
    void endPackage(String packageName) {
        Broadcasts.Proc p = process(packageName);
        if (p != null) {
            killProcess(packageName, p.pid, "package-changed",
                    ApplicationExitInfo.REASON_PACKAGE_STATE_CHANGE,
                    ApplicationExitInfo.SUBREASON_UNKNOWN, "change " + packageName);
            processDied(p);
        }
    }

    /**
     * The process state of the app process {@code pid}, as OomAdjuster
     * would rank it from what the system server knows: its activities
     * first, then the services it runs; an attached process with neither
     * is a cached empty one.
     */
    int processState(int pid) {
        int st = mAtm.activityProcessState(pid);
        if (st >= 0 && st <= ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND) {
            return st;
        }
        if (mAppServices != null && mAppServices.hasServices(pid)) {
            return ActivityManager.PROCESS_STATE_SERVICE;
        }
        return st >= 0 ? st : ActivityManager.PROCESS_STATE_CACHED_EMPTY;
    }

    /** The importance of the app process {@code pid}, as its own target SDK sees it. */
    int importanceOf(int pid) {
        Broadcasts.Proc proc = procOf(pid);
        ApplicationInfo ai = proc != null ? mPackages.applicationInfo(proc.packageName, 0) : null;
        return importanceOf(pid, ai != null ? ai.targetSdkVersion : 0);
    }

    private int importanceOf(int pid, int targetSdk) {
        return ActivityManager.RunningAppProcessInfo.procStateToImportanceForTargetSdk(
                processState(pid), targetSdk);
    }

    private Broadcasts.Proc procOf(int pid) {
        synchronized (mProcs) {
            for (Broadcasts.Proc p : mProcs.values()) {
                if (p.pid == pid) {
                    return p;
                }
            }
        }
        return null;
    }

    /**
     * The caller's own process, as ProcessList.fillInProcMemInfoLOSP fills
     * it: its pid and uid, whether it has activities, its process state and
     * the importance an app of its target SDK sees. The trim level is 0:
     * Andruna sends no onTrimMemory. A caller that is not an app process
     * of this system server gets {@code outState} unchanged, as Android.
     */
    @Override
    public void getMyMemoryState(ActivityManager.RunningAppProcessInfo outState) {
        if (outState == null) {
            throw new IllegalArgumentException("outState is null");
        }
        int pid = Binder.getCallingPid();
        Broadcasts.Proc proc = procOf(pid);
        if (proc == null) {
            return;
        }
        ApplicationInfo ai = mPackages.applicationInfo(proc.packageName, 0);
        int state = processState(pid);
        outState.pid = pid;
        outState.uid = proc.uid;
        if (mAtm.hasActivities(pid)) {
            outState.flags |= android.app.RunningAppProcessInfo.FLAG_HAS_ACTIVITIES;
        }
        outState.lastTrimLevel = 0;
        outState.importance = ActivityManager.RunningAppProcessInfo
                .procStateToImportanceForTargetSdk(state, ai != null ? ai.targetSdkVersion : 0);
        outState.lru = 0;
        outState.importanceReasonCode =
                ActivityManager.RunningAppProcessInfo.REASON_UNKNOWN;
        outState.processState = state;
        outState.isFocused = state == ActivityManager.PROCESS_STATE_TOP;
    }

    /**
     * The caller's own processes, as Android answers an app without
     * REAL_GET_TASKS since API 21: the one process of its package here,
     * with its process name, pid, uid and importance
     * ({@link #getMyMemoryState}). A caller that is not an app process of
     * this system server gets an empty list.
     */
    @Override
    public List<ActivityManager.RunningAppProcessInfo> getRunningAppProcesses() {
        int pid = Binder.getCallingPid();
        Broadcasts.Proc proc = procOf(pid);
        List<ActivityManager.RunningAppProcessInfo> list = new java.util.ArrayList<>();
        if (proc == null) {
            return list;
        }
        ApplicationInfo ai = mPackages.applicationInfo(proc.packageName, 0);
        String name = ai != null && ai.processName != null ? ai.processName : proc.packageName;
        ActivityManager.RunningAppProcessInfo info = new ActivityManager.RunningAppProcessInfo(
                name, pid, new String[] {proc.packageName});
        getMyMemoryState(info);
        list.add(info);
        return list;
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
        android.os.Debug.MemoryInfo[] infos = new android.os.Debug.MemoryInfo[pids.length];
        for (int i = 0; i < infos.length; i++) {
            infos[i] = new android.os.Debug.MemoryInfo();
        }
        return infos;
    }

    /**
     * The PC's memory, as ActivityManager.MemoryInfo describes a device's:
     * total and available physical memory from the kernel's sysinfo
     * (andruna-lx answers it from Windows' GlobalMemoryStatusEx). Android's
     * threshold is the low memory killer's level for cached apps; Andruna
     * kills no app for memory, so the threshold is a sixteenth of the
     * total, and {@code lowMemory} says the available memory is below it.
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
        outInfo.lowMemory = avail < threshold;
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

    /** The attached process of {@code packageName}, or null. */
    public Broadcasts.Proc process(String packageName) {
        synchronized (mProcs) {
            return mProcs.get(packageName);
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
        services.setProcessStarter(pkg -> ensureServiceProcess(pkg, "service"));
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
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        if (service != null && service.hasFileDescriptors()) {
            throw new IllegalArgumentException("File descriptors passed in Intent");
        }
        ComponentName cn = service == null ? null : service.getComponent();
        if (cn == null) {
            // Android requires explicit service intents since API 21.
            throw new IllegalArgumentException("Service Intent must be explicit: " + service);
        }
        long ident = Binder.clearCallingIdentity();
        try {
            return startServiceAs(cn, service, uid, "service");
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Starts the service {@code cn} for {@code callerUid}, checked as
     * ActiveServices does ({@link ServiceRules}); its process is started
     * through sysd when it does not run (ADR 0104). The component, or null
     * when there is no such service.
     */
    ComponentName startServiceAs(ComponentName cn, Intent service, int callerUid,
            String reason) {
        if (mAppServices == null) {
            return null;
        }
        android.content.pm.ServiceInfo info = mPackages.serviceInfo(cn, 0);
        if (info == null) {
            return null;
        }
        checkServiceAccess(info, callerUid);
        ComponentName r = mAppServices.start(cn, service,
                mUriGrants.needed(callerUid, cn.getPackageName(), service));
        ensureServiceProcess(cn.getPackageName(), reason);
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
     * Asks sysd for {@code pkg}'s process when it does not run, so its
     * pending services come up when it attaches; off the caller's thread,
     * as Android brings services up asynchronously.
     */
    private void ensureServiceProcess(String pkg, String reason) {
        if (mAppServices.process(pkg) != null) {
            return;
        }
        mServiceStarts.execute(() -> {
            if (startProcess(pkg, reason, Broadcasts.START_TIMEOUT_MS) == null) {
                int n = mAppServices.dropPending(pkg);
                Slog.w(TAG, "the process of " + pkg + " did not start; " + n
                        + " pending service(s) dropped");
            }
        });
    }

    /**
     * The service an app's bind names: its explicit component, or the
     * first service of the intent's package whose filters match (the
     * client requires one of them since API 21); null when none.
     */
    private ComponentName resolveService(Intent service, String resolvedType) {
        ComponentName cn = service.getComponent();
        if (cn != null) {
            return cn;
        }
        if (service.getPackage() == null) {
            return null;
        }
        java.util.List<android.content.pm.ResolveInfo> r =
                mPackages.query(service, resolvedType, 0, true, false);
        return r.isEmpty() ? null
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
     * false) when no enabled service matches, as Android answers. Isolated
     * instances ({@code instanceName}) are not supported (0, counted).
     */
    @Override
    public int bindServiceInstance(IApplicationThread caller, IBinder token, Intent service,
            String resolvedType, IServiceConnection connection, long flags, String instanceName,
            String callingPackage, int userId) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        if (service != null && service.hasFileDescriptors()) {
            throw new IllegalArgumentException("File descriptors passed in Intent");
        }
        if (service == null || connection == null) {
            throw new IllegalArgumentException("service or connection is null");
        }
        if (instanceName != null) {
            Missing.count(uid, NAME + ".bindServiceInstance.instanceName");
            return 0;
        }
        ComponentName cn = resolveService(service, resolvedType);
        if (cn == null || mAppServices == null) {
            return 0;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            android.content.pm.ServiceInfo info = mPackages.serviceInfo(cn, 0);
            if (info == null) {
                return 0;
            }
            checkServiceAccess(info, uid);
            int r = mAppServices.bindApp(cn, service, connection, flags, uid, callingPackage);
            if (r != 0 && (flags & android.content.Context.BIND_AUTO_CREATE) != 0) {
                ensureServiceProcess(cn.getPackageName(), "service");
            }
            return r;
        } finally {
            Binder.restoreCallingIdentity(ident);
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
        ComponentName cn = service == null ? null : service.getComponent();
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
        if (mAppServices == null || !mAppServices.isStarted(className, token)) {
            return;
        }
        // The service's notification is posted as the app's own; there is
        // no process priority to raise.
        android.app.INotificationManager nm = mNotifications;
        if (nm == null || id == 0) {
            return;
        }
        String pkg = className.getPackageName();
        try {
            if (notification != null) {
                nm.enqueueNotificationWithTag(pkg, pkg, null, id, notification, 0);
            } else if ((flags & android.app.Service.STOP_FOREGROUND_REMOVE) != 0) {
                nm.cancelNotificationWithTag(pkg, pkg, null, id, 0);
            }
        } catch (RemoteException e) {
            Slog.w(TAG, "foreground notification of " + className, e);
        }
    }

    @Override
    public int getForegroundServiceType(ComponentName className, IBinder token) {
        return 0;
    }

    /** The notification service, for foreground services' notifications. */
    public void setNotifications(android.app.INotificationManager notifications) {
        mNotifications = notifications;
    }

    @Override
    public void serviceDoneExecuting(IBinder token, int type, int startId, int res) {
        // There is no ANR timer to stop; what onStartCommand returned says
        // whether the service comes back after its process ended.
        if (type == android.app.ActivityThread.SERVICE_DONE_EXECUTING_START
                && mAppServices != null) {
            mAppServices.startDone(token, startId, res);
        }
    }

    @Override
    public void unbindFinished(IBinder token, IBinder bindToken) {
        if (mAppServices != null) {
            mAppServices.unbindFinished(token, bindToken);
        }
    }

    @Override
    public void finishAttachApplication(long startSeq, long timestampApplicationOnCreateNs) {
        // ActivityThread calls this after Application.onCreate returned
        // (handleBindApplication); sysd logs it as application_created.
        String pkg;
        synchronized (mBinding) {
            pkg = mBinding.remove(startSeq);
        }
        Slog.i(TAG, "application of start sequence " + startSeq + " created");
        if (pkg != null) {
            Control.reply("created " + pkg + " " + Binder.getCallingPid() + " " + startSeq);
        }
    }

    @Override
    public ContentProviderHolder getContentProvider(IApplicationThread caller,
            String callingPackage, String name, int userId, boolean stable) {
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
            mProviders.ref(Binder.getCallingPid(), connection, stable ? -1 : 0, stable ? 0 : -1);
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
        mUriGrants.grant(Binder.getCallingUid(), targetPkg, uri, mode);
    }

    @Override
    public void revokeUriPermission(IApplicationThread caller, String targetPkg,
            android.net.Uri uri, int mode, int userId) {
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
                + (crashInfo != null ? crashInfo.exceptionClassName + ": "
                        + crashInfo.exceptionMessage : ""));
        // Its exit record says crash (the process ends after this call);
        // its importance is the one it had while running.
        mExits.crashed(pid);
    }

    @Override
    public boolean handleApplicationWtf(IBinder app, String tag, boolean system,
            ApplicationErrorReport.ParcelableCrashInfo crashInfo, int immediateCallerPid) {
        Slog.w(TAG, "wtf from pid " + Binder.getCallingPid() + " (" + tag + "): "
                + (crashInfo != null ? crashInfo.exceptionMessage : ""));
        // Not fatal (Android's default unless the debug setting says so).
        return false;
    }

    @Override
    public int getCurrentUserId() {
        return Packages.USER;
    }

    @Override
    public void setRenderThread(int tid) {
        // Scheduling priority of the render thread: Windows schedules it.
    }
}
