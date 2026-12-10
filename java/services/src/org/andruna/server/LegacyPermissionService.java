package org.andruna.server;

import android.Manifest;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.os.Binder;
import android.os.Build;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.permission.ILegacyPermissionManager;

import org.andruna.server.gen.UnsupportedILegacyPermissionManager;

/**
 * {@code legacy_permission} (ADR 0139): whether a process may read the
 * device's identifiers or its phone number. Every app's
 * {@code PermissionManager} asks for the service when it is made; the two
 * checks answer as Android's:
 *
 * <ul>
 *   <li>An app may ask about itself only (SecurityException otherwise).
 *   <li>Identifiers: granted to the system only. No app holds
 *       READ_PRIVILEGED_PHONE_STATE, and there is no device owner.
 *   <li>The phone number: granted with READ_PHONE_NUMBERS or READ_SMS, or
 *       READ_PHONE_STATE for apps that target API 29 or lower. The PC has
 *       no number either way.
 * </ul>
 *
 * <p>Default permission grants for carrier, IMS and similar apps (the
 * system's calls): Android's unsupported path ({@link Coverage}).
 */
public final class LegacyPermissionService extends UnsupportedILegacyPermissionManager {
    public static final String NAME = "legacy_permission";

    private final Coverage mCoverage;
    private final Control mControl;
    private final Packages mPackages;

    public LegacyPermissionService(Control control, Packages packages) {
        mControl = control;
        mPackages = packages;
        mCoverage = new Coverage(NAME, getClass(), ILegacyPermissionManager.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    private void checkCaller(String packageName, String message, int pid, int uid) {
        int callingUid = Binder.getCallingUid();
        int callingPid = Binder.getCallingPid();
        if (callingUid >= Process.FIRST_APPLICATION_UID
                && (callingUid != uid || callingPid != pid)) {
            throw new SecurityException("Calling uid " + callingUid + ", pid " + callingPid
                    + " cannot access for package " + packageName + " (uid=" + uid + ", pid="
                    + pid + "): " + message);
        }
        if (packageName != null) {
            Callers.checkPackage(mControl, uid, packageName);
        }
    }

    private static boolean holds(String permission, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public int checkDeviceIdentifierAccess(String packageName, String message,
            String callingFeatureId, int pid, int uid) {
        checkCaller(packageName, message, pid, uid);
        return uid == Process.SYSTEM_UID || uid == Process.ROOT_UID
                || holds(Manifest.permission.READ_PRIVILEGED_PHONE_STATE, uid)
                ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
    }

    @Override
    public int checkPhoneNumberAccess(String packageName, String message,
            String callingFeatureId, int pid, int uid) {
        checkCaller(packageName, message, pid, uid);
        if (holds(Manifest.permission.READ_PRIVILEGED_PHONE_STATE, uid)) {
            return PackageManager.PERMISSION_GRANTED;
        }
        if (packageName == null) {
            return PackageManager.PERMISSION_DENIED;
        }
        ApplicationInfo ai = mPackages.applicationInfo(packageName, 0);
        boolean preR = ai != null && ai.targetSdkVersion <= Build.VERSION_CODES.Q;
        return preR && holds(Manifest.permission.READ_PHONE_STATE, uid)
                || holds(Manifest.permission.READ_PHONE_NUMBERS, uid)
                || holds(Manifest.permission.READ_SMS, uid)
                ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
    }
}
