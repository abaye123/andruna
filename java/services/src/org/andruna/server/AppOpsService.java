package org.andruna.server;

import android.app.AppOpsManager;
import android.app.SyncNotedAppOp;
import android.os.Parcel;
import android.os.RemoteException;

import com.android.internal.app.IAppOpsService;

import org.andruna.server.gen.UnsupportedIAppOpsService;

/**
 * {@code appops}: every operation has Android's default mode
 * ({@code AppOpsManager.opToDefaultMode}), except the special app accesses
 * the user allowed for a package (all files access, ADR 0146; drawing over
 * other apps and changing system settings, ADR 0203): sysd
 * announces their app ops with the package, and they are
 * {@code MODE_ALLOWED}. Other per-app modes are not stored yet. Notes are
 * not recorded.
 *
 * <p>Implemented: checkOperation, checkOperationForDevice, checkOperationRaw,
 * checkOperationRawForDevice, checkAudioOperation, noteOperation,
 * noteOperationForDevice, checkPackage. Every check must be implemented: an
 * unsupported int method answers 0, which is MODE_ALLOWED. Other methods:
 * Android's unsupported path.
 */
public final class AppOpsService extends UnsupportedIAppOpsService {
    public static final String NAME = "appops";
    private final Packages mPackages;
    private final Coverage mCoverage;

    public AppOpsService(Packages packages) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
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
        return super.onTransact(code, data, reply, flags);
    }

    private int mode(int code, int uid, String packageName) {
        if (packageName != null && mPackages.uid(packageName) != uid) {
            return AppOpsManager.MODE_ERRORED;
        }
        if (Permissions.opAllowed(AppOpsManager.opToPublicName(code), uid, packageName)) {
            return AppOpsManager.MODE_ALLOWED;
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
        return mode(code, uid, packageName);
    }

    @Override
    public int checkOperationRawForDevice(int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId) {
        return mode(code, uid, packageName);
    }

    /** No audio restrictions are set: the operation's own mode. */
    @Override
    public int checkAudioOperation(int code, int usage, int uid, String packageName) {
        return mode(code, uid, packageName);
    }

    @Override
    public SyncNotedAppOp noteOperationForDevice(int code, int uid, String packageName,
            String attributionTag, int virtualDeviceId, boolean shouldCollectAsyncNotedOp,
            String message, boolean shouldCollectMessage) {
        return new SyncNotedAppOp(mode(code, uid, packageName), code, attributionTag,
                packageName);
    }

    @Override
    public SyncNotedAppOp noteOperation(int code, int uid, String packageName,
            String attributionTag, boolean shouldCollectAsyncNotedOp, String message,
            boolean shouldCollectMessage) {
        return new SyncNotedAppOp(mode(code, uid, packageName), code, attributionTag,
                packageName);
    }

    @Override
    public int checkPackage(int uid, String packageName) {
        return mPackages.uid(packageName) == uid ? AppOpsManager.MODE_ALLOWED
                : AppOpsManager.MODE_ERRORED;
    }
}
