package org.andruna.server;

import android.content.AttributionSourceState;
import android.content.pm.permission.SplitPermissionInfoParcelable;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.permission.IPermissionManager;

import org.andruna.server.gen.UnsupportedIPermissionManager;

import java.util.ArrayList;
import java.util.List;

/**
 * {@code permissionmgr}: permission checks ({@link Permissions}).
 *
 * <p>Implemented: checkPermission, checkUidPermission, getSplitPermissions,
 * shouldShowRequestPermissionRationale, registerAttributionSource.
 * Other methods (grants, flags, listeners): Android's unsupported path.
 */
public final class PermissionManagerService extends UnsupportedIPermissionManager {
    public static final String NAME = "permissionmgr";
    private final Packages mPackages;
    private final Coverage mCoverage;

    public PermissionManagerService(Packages packages) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
        mCoverage = new Coverage(NAME, getClass(), IPermissionManager.Stub.class);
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

    @Override
    public int checkPermission(String packageName, String permissionName,
            String persistentDeviceId, int userId) {
        int uid = mPackages.uid(packageName);
        return uid < 0 ? android.content.pm.PackageManager.PERMISSION_DENIED
                : Permissions.check(permissionName, uid);
    }

    @Override
    public int checkUidPermission(int uid, String permissionName, int deviceId) {
        return Permissions.check(permissionName, uid);
    }

    /**
     * The source keeps its token (null here left the app's context without
     * one, and its started ops without a client). Nothing is registered as
     * trusted: isRegisteredAttributionSource stays false.
     */
    @Override
    public IBinder registerAttributionSource(AttributionSourceState source) {
        if (source.uid != Binder.getCallingUid()) {
            throw new SecurityException("Cannot register attribution source for uid:" + source.uid
                    + " from uid:" + Binder.getCallingUid());
        }
        return source.token != null ? source.token : new Binder();
    }

    /**
     * Whether the app should explain before asking again: the user denied
     * the runtime permission once (not twice, "don't ask again"), as sysd
     * reports (ADR 0134).
     */
    @Override
    public boolean shouldShowRequestPermissionRationale(String packageName,
            String permissionName, int deviceId, int userId) {
        return Permissions.rationale(packageName, permissionName);
    }

    /** A split-permission entry without targetSdk applies to every app. */
    private static final int ALL = Build.VERSION_CODES.CUR_DEVELOPMENT + 1;

    /**
     * The split permissions of AOSP's frameworks/base/data/etc/platform.xml
     * at android-17.0.0_r1 (name, the permission it adds, the target SDK
     * below which it is added, the aconfig flag that enables it): a
     * permission split into several since an app's target SDK is granted
     * the new ones too when the app asks for the old one.
     */
    private static final Object[][] SPLITS = {
        {"android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION", ALL, null},
        {"android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.READ_EXTERNAL_STORAGE", ALL, null},
        {"android.permission.READ_CONTACTS", "android.permission.READ_CALL_LOG", 16, null},
        {"android.permission.WRITE_CONTACTS", "android.permission.WRITE_CALL_LOG", 16, null},
        {"android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_BACKGROUND_LOCATION", 29, null},
        {"android.permission.ACCESS_COARSE_LOCATION", "android.permission.ACCESS_BACKGROUND_LOCATION", 29, null},
        {"android.permission.READ_EXTERNAL_STORAGE", "android.permission.ACCESS_MEDIA_LOCATION", 29, null},
        {"android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.ACCESS_MEDIA_LOCATION", 29, null},
        {"android.permission.BLUETOOTH", "android.permission.BLUETOOTH_SCAN", 31, null},
        {"android.permission.BLUETOOTH", "android.permission.BLUETOOTH_CONNECT", 31, null},
        {"android.permission.BLUETOOTH", "android.permission.BLUETOOTH_ADVERTISE", 31, null},
        {"android.permission.BLUETOOTH_ADMIN", "android.permission.BLUETOOTH_SCAN", 31, null},
        {"android.permission.BLUETOOTH_ADMIN", "android.permission.BLUETOOTH_CONNECT", 31, null},
        {"android.permission.BLUETOOTH_ADMIN", "android.permission.BLUETOOTH_ADVERTISE", 31, null},
        {"android.permission.BODY_SENSORS", "android.permission.BODY_SENSORS_BACKGROUND", 33, null},
        {"android.permission.BODY_SENSORS", "android.permission.health.READ_HEART_RATE", 36, null},
        {"android.permission.BODY_SENSORS_BACKGROUND",
                "android.permission.health.READ_HEALTH_DATA_IN_BACKGROUND", 36, null},
        {"android.permission.READ_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_AUDIO", 33, null},
        {"android.permission.READ_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_VIDEO", 33, null},
        {"android.permission.READ_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_IMAGES", 33, null},
        {"android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_AUDIO", 33, null},
        {"android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_VIDEO", 33, null},
        {"android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_IMAGES", 33, null},
        {"android.permission.READ_MEDIA_IMAGES",
                "android.permission.READ_MEDIA_VISUAL_USER_SELECTED", ALL, null},
        {"android.permission.READ_MEDIA_VIDEO",
                "android.permission.READ_MEDIA_VISUAL_USER_SELECTED", ALL, null},
        {"android.permission.ACCESS_MEDIA_LOCATION",
                "android.permission.READ_MEDIA_VISUAL_USER_SELECTED", ALL, null},
        // Behind an aconfig flag; every flag is disabled in Andruna's build.
        {"android.permission.INTERNET", "android.permission.ACCESS_LOCAL_NETWORK", 37,
                "android.permission.flags.access_local_network_permission_enabled"},
    };

    @Override
    public List<SplitPermissionInfoParcelable> getSplitPermissions(boolean includeDisabled) {
        List<SplitPermissionInfoParcelable> out = new ArrayList<>();
        for (Object[] s : SPLITS) {
            String flag = (String) s[3];
            if (flag != null && !includeDisabled) {
                continue;
            }
            List<String> added = new ArrayList<>();
            added.add((String) s[1]);
            out.add(new SplitPermissionInfoParcelable((String) s[0], added, (Integer) s[2],
                    flag, false));
        }
        return out;
    }
}
