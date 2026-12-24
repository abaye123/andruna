package org.andruna.server;

import android.Manifest;
import android.app.AppOpsManager;
import android.app.SyncNotedAppOp;
import android.companion.virtual.VirtualDeviceManager;
import android.content.AttributionSource;
import android.content.AttributionSourceState;
import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.UserHandle;
import android.util.Slog;

import com.android.internal.app.IAppOpsCallback;
import com.android.internal.app.IAppOpsService;

import org.andruna.server.gen.UnsupportedIAppOpsService;

import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Consumer;

/**
 * {@code appops}: every operation has Android's default mode
 * ({@code AppOpsManager.opToDefaultMode}), except the special app accesses
 * the user allowed for a package (all files access, ADR 0146; drawing over
 * other apps and changing system settings, ADR 0203): sysd
 * announces their app ops with the package, and they are
 * {@code MODE_ALLOWED}; and the ops of runtime permissions (and all that
 * give the location), which are ignored for an app that does not hold the
 * permission; those of the camera, the microphone and the location are
 * {@code MODE_FOREGROUND}, allowed while the app is in use (ADR 0248).
 * Other per-app modes are not stored yet.
 *
 * <p>Started ops are kept as on Android ({@link StartedOps}): the client's
 * token, op, uid, package, attribution tag and number of starts, until they
 * are finished or the token's process dies. Who may note, start and finish
 * an op for whom is Android's rule: a process for its own uid; for another
 * uid only with {@code UPDATE_APP_OPS_STATS} (else SecurityException), or
 * as that app's proxy: the op must be allowed for the proxied app, then
 * starts for the proxy, then for the proxied app.
 *
 * <p>When a process that may do so for other uids (microG) notes or starts a
 * location op for an app, sysd is told that the app gets the location
 * ({@link ServedApps}), and its window shows the location indicator (ADR
 * 0145). An app cannot cause this for another app, nor end it for itself.
 *
 * <p>Not recorded: notes, refused ops, and when an op ran and how long;
 * so there is no usage history ({@code getOpsForPackage},
 * {@code getPackagesForOps}, {@code getHistoricalOps} tell nothing). The
 * watchers of modes are told ({@link ModeWatchers}), an app of its own uid
 * only. Not told: the watchers of active, started and noted ops, and the
 * {@code OnOpNotedCallback} of an app another process noted an op for.
 * Attribution tags are not checked against the manifests. There are no
 * virtual devices (ops on one are ignored) and no attribution sources
 * registered as trusted.
 *
 * <p>Implemented: checkOperation, checkOperationForDevice, checkOperationRaw,
 * checkOperationRawForDevice, checkAudioOperation, noteOperation,
 * noteOperationForDevice, noteProxyOperation, noteProxyOperationWithState,
 * startOperation, startOperationForDevice, startProxyOperation,
 * startProxyOperationWithState, finishOperation, finishOperationForDevice,
 * finishProxyOperation, finishProxyOperationWithState, isOperationActive,
 * isProxying, permissionToOpCode, checkPackage, startWatchingMode,
 * startWatchingModeWithFlags, stopWatchingMode. Every check must be
 * implemented: an unsupported int method answers 0, which is MODE_ALLOWED
 * (and the op COARSE_LOCATION). So must every note and start: their callers
 * read the mode of the answer without looking for null. Other methods:
 * Android's unsupported path.
 */
public final class AppOpsService extends UnsupportedIAppOpsService {
    public static final String NAME = "appops";
    private static final String TAG = "AndrunaAppOps";
    /** Less than the indicator's grace time in sysd (10 s). */
    private static final long LOCATION_RENEW_MS = 5_000;
    private static final long LOCATION_GAP_MS = 1_000;

    private final Packages mPackages;
    private final Coverage mCoverage;
    private final StartedOps<IBinder> mStarted = new StartedOps<>();
    /** The death links of the tokens with started ops; also guards starts and finishes. */
    private final Map<IBinder, IBinder.DeathRecipient> mClients = new IdentityHashMap<>();
    /** Set while this thread answers a call of another process. */
    private final ThreadLocal<Boolean> mRemote = new ThreadLocal<>();
    /** Whether the app of a uid may use what {@link WhileInUse} says now; until set, none may. */
    interface InUse {
        boolean mayUse(int uid, int uses);
    }

    private volatile InUse mInUse = (uid, uses) -> false;
    /** The apps another app gets the location for. */
    private final ServedApps mLocated;

    /** @param located tells sysd that a package gets the location through another app */
    public AppOpsService(Packages packages, Consumer<String> located) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
        mLocated = new ServedApps(() -> mStarted.servedByOthers(AppOpsService::location), located,
                LOCATION_RENEW_MS, LOCATION_GAP_MS);
        mCoverage = new Coverage(NAME, getClass(), IAppOpsService.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        mRemote.set(true);
        try {
            return super.onTransact(code, data, reply, flags);
        } finally {
            mRemote.remove();
        }
    }

    // --- who asks --------------------------------------------------------------

    /**
     * The uid that asks: the calling process's, or the system's when the
     * system server calls this object itself (Binder may still name the app
     * it is answering then).
     */
    private int callingUid() {
        return mRemote.get() != null ? Binder.getCallingUid() : Process.SYSTEM_UID;
    }

    private static boolean holds(String permission, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED;
    }

    /** Whether the caller may note, start and finish ops for other uids. */
    private boolean trustedCaller() {
        return holds(Manifest.permission.UPDATE_APP_OPS_STATS, callingUid());
    }

    /** Android's verifyIncomingUid and, for the uid of a proxy, verifyIncomingProxyUid. */
    private void verifyUid(int uid) {
        if (uid != callingUid() && !trustedCaller()) {
            throw new SecurityException("uid " + callingUid() + " does not have "
                    + Manifest.permission.UPDATE_APP_OPS_STATS + ".");
        }
    }

    /** Android's verifyIncomingOp. */
    private void verifyOp(int code) {
        if (code < 0 || code >= AppOpsManager._NUM_OP) {
            throw new IllegalArgumentException("Bad operation #" + code);
        }
        int caller = callingUid();
        if (AppOpsManager.opRestrictsRead(code)
                && !holds(Manifest.permission.MANAGE_APPOPS, caller)
                && !holds(Manifest.permission.GET_APP_OPS_STATS, caller)
                && !holds(Manifest.permission.MANAGE_APP_OPS_MODES, caller)) {
            throw new SecurityException("verifyIncomingOp: uid " + caller
                    + " does not have any of {MANAGE_APPOPS, GET_APP_OPS_STATS, "
                    + "MANAGE_APP_OPS_MODES}");
        }
    }

    // --- modes -----------------------------------------------------------------

    /** The ops that stand for getting the location. */
    private static boolean location(int code) {
        return switch (code) {
            case AppOpsManager.OP_COARSE_LOCATION, AppOpsManager.OP_FINE_LOCATION,
                    AppOpsManager.OP_GPS, AppOpsManager.OP_MONITOR_LOCATION,
                    AppOpsManager.OP_MONITOR_HIGH_POWER_LOCATION,
                    AppOpsManager.OP_COARSE_LOCATION_SOURCE,
                    AppOpsManager.OP_FINE_LOCATION_SOURCE -> true;
            default -> false;
        };
    }

    /** Whether the uid's permissions let it use the location op {@code code}. */
    private static boolean mayLocate(int code, int uid) {
        return holds(Manifest.permission.ACCESS_FINE_LOCATION, uid)
                || (AppOpsManager.opToSwitch(code) != AppOpsManager.OP_FINE_LOCATION
                && holds(Manifest.permission.ACCESS_COARSE_LOCATION, uid));
    }

    private boolean heldBySplit(String permission, int uid, String packageName) {
        ApplicationInfo ai = packageName != null ? mPackages.applicationInfo(packageName, 0)
                : null;
        return ai != null
                && PermissionManagerService.heldBySplit(permission, uid, ai.targetSdkVersion);
    }

    void setInUse(InUse inUse) {
        mInUse = inUse;
    }

    /**
     * What an app has to be in use for to use the op {@code code}
     * ({@link WhileInUse}), or 0: the camera, the microphone and the
     * location, unless the user allowed the location all the time.
     */
    private static int whileInUse(int code, int uid) {
        if (!UserHandle.isApp(uid)) {
            return 0;
        }
        if (location(code)) {
            return holds(Manifest.permission.ACCESS_BACKGROUND_LOCATION, uid) ? 0
                    : WhileInUse.LOCATION;
        }
        return switch (code) {
            case AppOpsManager.OP_CAMERA -> WhileInUse.CAMERA;
            case AppOpsManager.OP_RECORD_AUDIO -> WhileInUse.MICROPHONE;
            default -> 0;
        };
    }

    /**
     * The mode of the op now: {@code MODE_FOREGROUND} is allowed while the
     * app is in use and ignored else, as Android's AppOpsUidStateTracker
     * decides it.
     */
    private int mode(int code, int uid, String packageName) {
        int mode = rawMode(code, uid, packageName);
        if (mode != AppOpsManager.MODE_FOREGROUND) {
            return mode;
        }
        int uses = whileInUse(code, uid);
        return uses == 0 || mInUse.mayUse(uid, uses) ? AppOpsManager.MODE_ALLOWED
                : AppOpsManager.MODE_IGNORED;
    }

    /** {@link #mode} for the other services; the system itself may always. */
    int modeNow(int code, int uid) {
        return UserHandle.isApp(uid) ? mode(code, uid, null) : AppOpsManager.MODE_ALLOWED;
    }

    /** The mode that is set, which may be {@code MODE_FOREGROUND}. */
    private int rawMode(int code, int uid, String packageName) {
        int mode = setMode(code, uid, packageName);
        return mode == AppOpsManager.MODE_ALLOWED && whileInUse(code, uid) != 0
                ? AppOpsManager.MODE_FOREGROUND : mode;
    }

    private int setMode(int code, int uid, String packageName) {
        if (packageName != null && mPackages.uid(packageName) != uid) {
            return AppOpsManager.MODE_ERRORED;
        }
        if (location(code) && !mayLocate(code, uid)) {
            return AppOpsManager.MODE_IGNORED;
        }
        if (Permissions.opAllowed(AppOpsManager.opToPublicName(code), uid, packageName)) {
            return AppOpsManager.MODE_ALLOWED;
        }
        // The op of a runtime permission follows it (Android's
        // PermissionPolicyService).
        String permission = AppOpsManager.opToPermission(code);
        if (permission != null && UserHandle.isApp(uid)
                && AppOpsManager.opIsRuntimePermission(code) && !holds(permission, uid)
                && !heldBySplit(permission, uid, packageName)) {
            return AppOpsManager.MODE_IGNORED;
        }
        if (code == AppOpsManager.OP_USE_FULL_SCREEN_INTENT) {
            // Its default is MODE_ALLOWED; an app the user has not allowed
            // it has Android's "not allowed" (ADR 0237).
            return AppOpsManager.MODE_ERRORED;
        }
        // All files access included: MODE_DEFAULT, which follows
        // MANAGE_EXTERNAL_STORAGE, a signature permission no app holds,
        // until the user allows it (ADR 0146).
        return AppOpsManager.opToDefaultMode(code);
    }

    @Override
    public int checkOperation(int code, int uid, String packageName) {
        return mode(code, uid, packageName);
    }

    /**
     * The device variant AppOpsManager.checkOpNoThrow uses (Environment's
     * isExternalStorageManager among others). Unimplemented, its caller
     * read 0, MODE_ALLOWED: an app was told it held every operation, all
     * files access included, which the user never granted.
     */
    @Override
    public int checkOperationForDevice(int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId) {
        return mode(code, uid, packageName);
    }

    @Override
    public int checkOperationRaw(int code, int uid, String packageName, String attributionTag) {
        return rawMode(code, uid, packageName);
    }

    @Override
    public int checkOperationRawForDevice(int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId) {
        return rawMode(code, uid, packageName);
    }

    /** No audio restrictions are set: the operation's own mode. */
    @Override
    public int checkAudioOperation(int code, int usage, int uid, String packageName) {
        return mode(code, uid, packageName);
    }

    /** {@code OP_NONE} for a permission without an op: 0 would be COARSE_LOCATION. */
    @Override
    public int permissionToOpCode(String permission) {
        return permission == null ? AppOpsManager.OP_NONE
                : AppOpsManager.permissionToOpCode(permission);
    }

    @Override
    public int checkPackage(int uid, String packageName) {
        return mPackages.uid(packageName) == uid ? AppOpsManager.MODE_ALLOWED
                : AppOpsManager.MODE_ERRORED;
    }

    // --- watchers of modes -----------------------------------------------------

    private final ModeWatchers<IBinder> mWatchers = new ModeWatchers<>(AppOpsManager._NUM_OP,
            AppOpsManager::opToSwitch, new ModeWatchers.Modes() {
                @Override
                public int uid(String packageName) {
                    return mPackages.uid(packageName);
                }

                @Override
                public int set(int op, String packageName) {
                    return rawMode(op, uid(packageName), packageName);
                }

                @Override
                public int now(int op, String packageName) {
                    return mode(op, uid(packageName), packageName);
                }
            });
    /** The death links of the watchers; also guards their coming and going. */
    private final Map<IBinder, IBinder.DeathRecipient> mWatcherLinks = new HashMap<>();
    /** Compares the modes: whoever changes them holds locks that asking for a mode takes. */
    private final ExecutorService mTeller = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "appops-modes");
        t.setDaemon(true);
        return t;
    });

    @Override
    public void startWatchingMode(int op, String packageName, IAppOpsCallback callback) {
        startWatchingModeWithFlags(op, packageName, 0, callback);
    }

    /** As documented: without {@code WATCH_APPOPS} only changes of the caller's own uid. */
    @Override
    public void startWatchingModeWithFlags(int op, String packageName, int flags,
            IAppOpsCallback callback) {
        if (op < AppOpsManager.OP_NONE || op >= AppOpsManager._NUM_OP) {
            throw new IllegalArgumentException("Invalid op code: " + op);
        }
        if (callback == null) {
            return;
        }
        int uid = callingUid();
        boolean others = holds(Manifest.permission.WATCH_APPOPS, uid);
        IBinder who = callback.asBinder();
        synchronized (mWatcherLinks) {
            if (!mWatchers.add(who, uid, others, op, packageName, flags,
                    others ? mPackages.names() : mPackages.namesOf(uid))) {
                return;
            }
            IBinder.DeathRecipient d = () -> stopWatching(who);
            try {
                who.linkToDeath(d, 0);
                mWatcherLinks.put(who, d);
            } catch (RemoteException e) {
                mWatchers.remove(who);
            }
        }
    }

    @Override
    public void stopWatchingMode(IAppOpsCallback callback) {
        if (callback != null) {
            stopWatching(callback.asBinder());
        }
    }

    private void stopWatching(IBinder who) {
        synchronized (mWatcherLinks) {
            mWatchers.remove(who);
            IBinder.DeathRecipient d = mWatcherLinks.remove(who);
            if (d != null) {
                who.unlinkToDeath(d, 0);
            }
        }
    }

    /**
     * The permissions, the special accesses or the use of the package
     * changed: the watchers are told which modes did, a moment later.
     */
    void modesMayHaveChanged(String packageName) {
        mTeller.execute(() -> {
            try {
                mWatchers.changed(packageName).forEach(AppOpsService::tell);
            } catch (RuntimeException e) {
                Slog.e(TAG, "the watchers of modes were not told", e);
            }
        });
    }

    private static void tell(ModeWatchers.Call<IBinder> c) {
        if (AppOpsManager.opRestrictsRead(c.op)
                && !holds(Manifest.permission.MANAGE_APPOPS, c.watcher)
                && !holds(Manifest.permission.GET_APP_OPS_STATS, c.watcher)
                && !holds(Manifest.permission.MANAGE_APP_OPS_MODES, c.watcher)) {
            return;
        }
        try {
            IAppOpsCallback.Stub.asInterface(c.to).opChanged(c.op, c.uid, c.packageName,
                    VirtualDeviceManager.PERSISTENT_DEVICE_ID_DEFAULT);
        } catch (RemoteException e) {
            // Its death ends the watching.
        }
    }

    // --- notes -----------------------------------------------------------------

    private static SyncNotedAppOp answer(int mode, int code, String packageName, String tag) {
        return new SyncNotedAppOp(mode, code, tag, packageName);
    }

    /**
     * The mode of {@code code} for a note or a start: ignored on a virtual
     * device and for a uid without a package name, refused for a package
     * that is not the uid's.
     */
    private int modeToUse(int code, int uid, String packageName, int deviceId) {
        String pkg = AppOpsManager.resolvePackageName(uid, packageName);
        if (deviceId != Context.DEVICE_ID_DEFAULT || pkg == null) {
            return AppOpsManager.MODE_IGNORED;
        }
        return mode(code, uid, pkg);
    }

    /** An allowed op was noted or started for a package: is it served the location? */
    private void used(int code, int uid, String packageName) {
        if (location(code) && uid != callingUid() && trustedCaller()) {
            mLocated.served(AppOpsManager.resolvePackageName(uid, packageName));
        }
    }

    /** Notes the op for the package; its mode. */
    private int noted(int code, int uid, String packageName, int deviceId) {
        int mode = modeToUse(code, uid, packageName, deviceId);
        if (mode == AppOpsManager.MODE_ALLOWED) {
            used(code, uid, packageName);
        }
        return mode;
    }

    private SyncNotedAppOp note(int code, int uid, String packageName, String tag, int deviceId) {
        verifyUid(uid);
        verifyOp(code);
        return answer(noted(code, uid, packageName, deviceId), code, packageName, tag);
    }

    @Override
    public SyncNotedAppOp noteOperationForDevice(int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId, boolean shouldCollectAsyncNotedOp,
            String message, boolean shouldCollectMessage) {
        return note(code, uid, packageName, attributionTag, virtualDeviceId);
    }

    @Override
    public SyncNotedAppOp noteOperation(int code, int uid, String packageName,
            String attributionTag, boolean shouldCollectAsyncNotedOp, String message,
            boolean shouldCollectMessage) {
        return note(code, uid, packageName, attributionTag, Context.DEVICE_ID_DEFAULT);
    }

    /** The proxy's own op first, unless a trusted caller leaves it out; then the app's. */
    private SyncNotedAppOp noteProxy(int code, AttributionSource source, boolean skipProxy) {
        verifyUid(source.getUid());
        verifyOp(code);
        String pkg = source.getNextPackageName();
        String tag = source.getNextAttributionTag();
        if (!(skipProxy && trustedCaller())) {
            int proxyMode = noted(code, source.getUid(), source.getPackageName(),
                    source.getDeviceId());
            if (proxyMode != AppOpsManager.MODE_ALLOWED) {
                return answer(proxyMode, code, pkg, tag);
            }
        }
        return answer(noted(code, source.getNextUid(), pkg, source.getNextDeviceId()), code, pkg,
                tag);
    }

    @Override
    public SyncNotedAppOp noteProxyOperation(int code, AttributionSource attributionSource,
            boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage,
            boolean skipProxyOperation) {
        return noteProxy(code, attributionSource, skipProxyOperation);
    }

    @Override
    public SyncNotedAppOp noteProxyOperationWithState(int code,
            AttributionSourceState attributionSourceState, boolean shouldCollectAsyncNotedOp,
            String message, boolean shouldCollectMessage, boolean skipProxyOperation) {
        return noteProxy(code, new AttributionSource(attributionSourceState), skipProxyOperation);
    }

    // --- started ops -----------------------------------------------------------

    /** Android's shouldStartForMode. */
    private static boolean starts(int mode, boolean startIfModeDefault) {
        return mode == AppOpsManager.MODE_ALLOWED
                || (mode == AppOpsManager.MODE_DEFAULT && startIfModeDefault);
    }

    private StartedOps.Key<IBinder> key(IBinder token, int code, int uid, String packageName,
            String tag) {
        return new StartedOps.Key<>(callingUid(), token, code, uid,
                AppOpsManager.resolvePackageName(uid, packageName), tag);
    }

    /** Records a start; the death of its client ends it. */
    private void record(StartedOps.Key<IBinder> key, StartedOps.Proxy proxy) {
        IBinder token = key.token;
        synchronized (mClients) {
            if (!mClients.containsKey(token)) {
                IBinder.DeathRecipient d = () -> clientDied(token);
                try {
                    token.linkToDeath(d, 0);
                } catch (RemoteException e) {
                    // Nobody is left to finish the op.
                    throw new IllegalStateException("the client of the op is dead", e);
                }
                mClients.put(token, d);
            }
            mStarted.start(key, trustedCaller(), proxy);
        }
        used(key.op, key.uid, key.packageName);
    }

    private void clientDied(IBinder token) {
        int n;
        synchronized (mClients) {
            mClients.remove(token);
            n = mStarted.clientDied(token);
        }
        if (n > 0) {
            Slog.i(TAG, "a client died with " + n + " op(s) in progress: finished");
        }
    }

    /** Drops the death link of a token that has nothing left in progress. */
    private void release(IBinder token) {
        if (!mStarted.uses(token)) {
            IBinder.DeathRecipient d = mClients.remove(token);
            if (d != null) {
                token.unlinkToDeath(d, 0);
            }
        }
    }

    private void finish(StartedOps.Key<IBinder> key) {
        synchronized (mClients) {
            if (mStarted.finish(key)) {
                release(key.token);
                return;
            }
        }
        Slog.w(TAG, "Operation not started: uid=" + key.uid + " pkg=" + key.packageName
                + "(" + key.tag + ") op=" + AppOpsManager.opToName(key.op));
    }

    /** {@code package-reset}: what is in progress for the package ends. */
    public Map<String, Integer> forgetPackage(String packageName) {
        synchronized (mClients) {
            List<IBinder> tokens = mStarted.forgetPackage(packageName);
            tokens.forEach(this::release);
            return tokens.isEmpty() ? Map.of() : Map.of("started ops", tokens.size());
        }
    }

    private SyncNotedAppOp start(IBinder token, int code, int uid, String packageName, String tag,
            int deviceId, boolean startIfModeDefault) {
        verifyUid(uid);
        verifyOp(code);
        // Ops that only say how the data is used: the data's own op decides.
        int data = switch (code) {
            case AppOpsManager.OP_RECORD_AUDIO_HOTWORD,
                    AppOpsManager.OP_RECEIVE_AMBIENT_TRIGGER_AUDIO,
                    AppOpsManager.OP_RECORD_AUDIO_SANDBOXED -> AppOpsManager.OP_RECORD_AUDIO;
            case AppOpsManager.OP_CAMERA_SANDBOXED -> AppOpsManager.OP_CAMERA;
            default -> code;
        };
        if (data != code) {
            int dataMode = modeToUse(data, uid, packageName, deviceId);
            if (dataMode != AppOpsManager.MODE_ALLOWED) {
                return answer(dataMode, code, packageName, tag);
            }
        }
        int mode = modeToUse(code, uid, packageName, deviceId);
        if (!starts(mode, startIfModeDefault)) {
            return answer(mode, code, packageName, tag);
        }
        record(key(token, code, uid, packageName, tag), null);
        return answer(AppOpsManager.MODE_ALLOWED, code, packageName, tag);
    }

    @Override
    public SyncNotedAppOp startOperation(IBinder clientId, int code, int uid, String packageName,
            String attributionTag, boolean startIfModeDefault, boolean shouldCollectAsyncNotedOp,
            String message, boolean shouldCollectMessage, int attributionFlags,
            int attributionChainId) {
        return start(clientId, code, uid, packageName, attributionTag, Context.DEVICE_ID_DEFAULT,
                startIfModeDefault);
    }

    @Override
    public SyncNotedAppOp startOperationForDevice(IBinder clientId, int code, int uid,
            String packageName, String attributionTag, int virtualDeviceId,
            boolean startIfModeDefault, boolean shouldCollectAsyncNotedOp, String message,
            boolean shouldCollectMessage, int attributionFlags, int attributionChainId) {
        return start(clientId, code, uid, packageName, attributionTag, virtualDeviceId,
                startIfModeDefault);
    }

    /**
     * Whether the proxied app may is asked first, so that nothing starts for
     * the proxy when it may not; then the op starts for the proxy (unless a
     * trusted caller leaves it out), then for the proxied app.
     */
    private SyncNotedAppOp startProxy(IBinder token, int code, AttributionSource source,
            boolean startIfModeDefault, boolean skipProxy) {
        verifyUid(source.getUid());
        verifyOp(code);
        String proxy = source.getPackageName();
        String proxyTag = source.getAttributionTag();
        String pkg = source.getNextPackageName();
        String tag = source.getNextAttributionTag();
        int mode = modeToUse(code, source.getNextUid(), pkg, source.getNextDeviceId());
        if (!starts(mode, startIfModeDefault)) {
            return answer(mode, code, pkg, tag);
        }
        if (!(skipProxy && trustedCaller())) {
            int proxyMode = modeToUse(code, source.getUid(), proxy, source.getDeviceId());
            if (!starts(proxyMode, startIfModeDefault)) {
                return answer(proxyMode, code, proxy, proxyTag);
            }
            record(key(token, code, source.getUid(), proxy, proxyTag), null);
        }
        record(key(token, code, source.getNextUid(), pkg, tag),
                new StartedOps.Proxy(source.getUid(), proxy, proxyTag));
        return answer(AppOpsManager.MODE_ALLOWED, code, pkg, tag);
    }

    @Override
    public SyncNotedAppOp startProxyOperation(IBinder clientId, int code,
            AttributionSource attributionSource, boolean startIfModeDefault,
            boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage,
            boolean skipProxyOperation, int proxyAttributionFlags, int proxiedAttributionFlags,
            int attributionChainId) {
        return startProxy(clientId, code, attributionSource, startIfModeDefault,
                skipProxyOperation);
    }

    @Override
    public SyncNotedAppOp startProxyOperationWithState(IBinder clientId, int code,
            AttributionSourceState attributionSourceState, boolean startIfModeDefault,
            boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage,
            boolean skipProxyOperation, int proxyAttributionFlags, int proxiedAttributionFlags,
            int attributionChainId) {
        return startProxy(clientId, code, new AttributionSource(attributionSourceState),
                startIfModeDefault, skipProxyOperation);
    }

    /** Finishes the op of a package; nothing without a package or on a virtual device. */
    private void finish(IBinder token, int code, int uid, String packageName, String tag,
            int deviceId) {
        if (deviceId == Context.DEVICE_ID_DEFAULT
                && AppOpsManager.resolvePackageName(uid, packageName) != null) {
            finish(key(token, code, uid, packageName, tag));
        }
    }

    @Override
    public void finishOperationForDevice(IBinder clientId, int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId) {
        verifyUid(uid);
        verifyOp(code);
        finish(clientId, code, uid, packageName, attributionTag, virtualDeviceId);
    }

    @Override
    public void finishOperation(IBinder clientId, int code, int uid, String packageName,
            String attributionTag) {
        finishOperationForDevice(clientId, code, uid, packageName, attributionTag,
                Context.DEVICE_ID_DEFAULT);
    }

    @Override
    public void finishProxyOperation(IBinder clientId, int code,
            AttributionSource attributionSource, boolean skipProxyOperation) {
        AttributionSource s = attributionSource;
        verifyUid(s.getUid());
        verifyOp(code);
        if (!(skipProxyOperation && trustedCaller())) {
            finish(clientId, code, s.getUid(), s.getPackageName(), s.getAttributionTag(),
                    s.getDeviceId());
        }
        finish(clientId, code, s.getNextUid(), s.getNextPackageName(), s.getNextAttributionTag(),
                s.getNextDeviceId());
    }

    @Override
    public void finishProxyOperationWithState(IBinder clientId, int code,
            AttributionSourceState attributionSourceState, boolean skipProxyOperation) {
        finishProxyOperation(clientId, code, new AttributionSource(attributionSourceState),
                skipProxyOperation);
    }

    /** For another uid only with {@code WATCH_APPOPS}, as on Android. */
    @Override
    public boolean isOperationActive(int code, int uid, String packageName) {
        if (callingUid() != uid && !holds(Manifest.permission.WATCH_APPOPS, callingUid())) {
            return false;
        }
        verifyOp(code);
        String pkg = AppOpsManager.resolvePackageName(uid, packageName);
        return pkg != null && mStarted.active(code, uid, pkg);
    }

    @Override
    public boolean isProxying(int op, String proxyPackageName, String proxyAttributionTag,
            int proxiedUid, String proxiedPackageName) {
        if (proxyPackageName == null || proxiedPackageName == null) {
            throw new NullPointerException("a package name is null");
        }
        return mStarted.proxying(op, new StartedOps.Proxy(callingUid(), proxyPackageName,
                proxyAttributionTag), proxiedUid, proxiedPackageName);
    }
}
