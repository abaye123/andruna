package org.andruna.server;

import android.content.AttributionSourceState;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageParser;
import android.content.pm.ParceledListSlice;
import android.content.pm.PermissionGroupInfo;
import android.content.pm.PermissionInfo;
import android.content.pm.permission.SplitPermissionInfoParcelable;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.UserHandle;
import android.permission.IPermissionManager;

import org.andruna.server.gen.UnsupportedIPermissionManager;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * {@code permissionmgr}: permission checks ({@link Permissions}).
 *
 * <p>Implemented: checkPermission, checkUidPermission, getSplitPermissions,
 * shouldShowRequestPermissionRationale, registerAttributionSource, and the
 * declarations of permissions and groups (getPermissionInfo,
 * getPermissionGroupInfo, getAllPermissionGroups, queryPermissionsByGroup):
 * the platform's from framework-res's manifest ({@link PlatformPermissions}),
 * then the installed packages' from theirs, the first declaration of a name
 * being its owner's ({@link PermissionRules}).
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
        // As Android: only for a package of the caller's.
        int uid = Binder.getCallingUid();
        return (!UserHandle.isApp(uid) || mPackages.uid(packageName) == uid)
                && Permissions.rationale(packageName, permissionName);
    }

    // --- declared permissions and groups -------------------------------------------

    /**
     * The declaration of the permission's owner, or null when nobody
     * declares it ({@code NameNotFoundException} in the app). An app that
     * targets an API level below 26 is told the base protection level
     * only, as Android tells it.
     */
    @Override
    public PermissionInfo getPermissionInfo(String permissionName, String packageName,
            int flags) {
        PermissionRules.Declared<PermissionInfo> d = permissions(flags).get(permissionName);
        if (d == null) {
            return null;
        }
        PermissionInfo out = new PermissionInfo(d.info);
        out.protectionLevel = PermissionRules.levelFor(d.info.protectionLevel,
                callerTargetSdk(packageName));
        return out;
    }

    @Override
    public PermissionGroupInfo getPermissionGroupInfo(String groupName, int flags) {
        PermissionRules.Declared<PermissionGroupInfo> d = groups(flags).get(groupName);
        return d != null ? new PermissionGroupInfo(d.info) : null;
    }

    @Override
    public ParceledListSlice<PermissionGroupInfo> getAllPermissionGroups(int flags) {
        List<PermissionGroupInfo> out = new ArrayList<>();
        for (PermissionRules.Declared<PermissionGroupInfo> d : groups(flags).values()) {
            out.add(new PermissionGroupInfo(d.info));
        }
        return new ParceledListSlice<>(out);
    }

    /** The permissions of a group, or of none (null); null for an unknown group. */
    @Override
    public ParceledListSlice<PermissionInfo> queryPermissionsByGroup(String groupName,
            int flags) {
        List<PermissionInfo> found = PermissionRules.inGroup(permissions(flags).values(),
                groups(flags), groupName);
        if (found == null) {
            return null;
        }
        List<PermissionInfo> out = new ArrayList<>();
        for (PermissionInfo p : found) {
            out.add(new PermissionInfo(p));
        }
        return new ParceledListSlice<>(out);
    }

    /**
     * The target SDK of {@code packageName}, which asks: the current one
     * for the system's own callers and for a package that is not known,
     * as {@code getPermissionInfoCallingTargetSdkVersion}.
     */
    private int callerTargetSdk(String packageName) {
        int appId = UserHandle.getAppId(Binder.getCallingUid());
        if (appId == Process.ROOT_UID || appId == Process.SYSTEM_UID
                || appId == Process.SHELL_UID || packageName == null) {
            return Build.VERSION_CODES.CUR_DEVELOPMENT;
        }
        ApplicationInfo ai = mPackages.applicationInfo(packageName, 0);
        return ai != null ? ai.targetSdkVersion : Build.VERSION_CODES.CUR_DEVELOPMENT;
    }

    /** The declared permissions by name, each its owner's: the platform's, then the packages'. */
    private Map<String, PermissionRules.Declared<PermissionInfo>> permissions(int flags) {
        List<List<PermissionRules.Declared<PermissionInfo>>> all = new ArrayList<>();
        all.add(PlatformPermissions.get().permissions);
        for (String name : mPackages.names()) {
            PackageParser.Package p = Packages.FRAMEWORK.equals(name) ? null : mPackages.get(name);
            if (p == null) {
                continue;
            }
            List<PermissionRules.Declared<PermissionInfo>> one = new ArrayList<>();
            for (PackageParser.Permission perm : p.permissions) {
                if (!perm.tree) {
                    PermissionInfo pi = PackageParser.generatePermissionInfo(perm, flags);
                    one.add(new PermissionRules.Declared<>(pi.name, pi.group, pi));
                }
            }
            all.add(one);
        }
        return PermissionRules.owners(all);
    }

    /** The declared permission groups by name, as {@link #permissions}. */
    private Map<String, PermissionRules.Declared<PermissionGroupInfo>> groups(int flags) {
        List<List<PermissionRules.Declared<PermissionGroupInfo>>> all = new ArrayList<>();
        all.add(PlatformPermissions.get().groups);
        for (String name : mPackages.names()) {
            PackageParser.Package p = Packages.FRAMEWORK.equals(name) ? null : mPackages.get(name);
            if (p == null) {
                continue;
            }
            List<PermissionRules.Declared<PermissionGroupInfo>> one = new ArrayList<>();
            for (PackageParser.PermissionGroup g : p.permissionGroups) {
                PermissionGroupInfo gi = PackageParser.generatePermissionGroupInfo(g, flags);
                one.add(new PermissionRules.Declared<>(gi.name, null, gi));
            }
            all.add(one);
        }
        return PermissionRules.owners(all);
    }

    /**
     * Whether {@code uid} holds a permission of which {@code permission} was
     * split for apps that target an API level above {@code targetSdk}:
     * Android gives it such an app with the old one.
     */
    static boolean heldBySplit(String permission, int uid, int targetSdk) {
        for (Object[] s : SPLITS) {
            if (s[1].equals(permission) && s[3] == null && targetSdk < (Integer) s[2]
                    && Permissions.check((String) s[0], uid)
                            == android.content.pm.PackageManager.PERMISSION_GRANTED) {
                return true;
            }
        }
        return false;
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
