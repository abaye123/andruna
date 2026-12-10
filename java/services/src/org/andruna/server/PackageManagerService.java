package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.IPackageManager;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.PackageParser;
import android.content.pm.ProviderInfo;
import android.content.pm.ResolveInfo;
import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIPackageManager;

import java.util.List;

/**
 * {@code package}: package queries from the packages sysd announced, parsed
 * by the framework's parser ({@link Packages}).
 *
 * <p>Implemented: getPackageInfo, getApplicationInfo, getActivityInfo,
 * getProviderInfo, resolveContentProvider (the providers of announced
 * packages), getInstalledPackages, getInstalledApplications,
 * queryIntentActivities (sysd announces every installed package),
 * getPackagesForUid, getNameForUid (the platform and the WebView provider,
 * {@link WebViewPackage}, are system packages sysd does not announce),
 * resolveIntent (explicit components, a package's launcher activity, and
 * the intents {@link UriHandoff} hands to Windows' handlers, which
 * queryIntentActivities lists too; ADR 0160),
 * hasSystemFeature (the features of {@link SystemFeatures}),
 * getComponentEnabledSetting and setComponentEnabledSetting
 * ({@link ComponentStates}), queryIntentContentProviders, notifyDexLoad,
 * getPackageInstaller ({@link PackageInstallerService}). Every
 * other method is Android's unsupported path ({@link Coverage}).
 */
public final class PackageManagerService extends UnsupportedIPackageManager {
    public static final String NAME = "package";
    private static final String TAG = "AndrunaPackageManager";
    private final Packages mPackages;
    private final Control mControl;
    private final Coverage mCoverage;
    private final PackageInstallerService mInstaller = new PackageInstallerService();

    public PackageManagerService(Packages packages, Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), IPackageManager.Stub.class);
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
    public PackageInfo getPackageInfo(String packageName, long flags, int userId) {
        if (UriHandoff.PACKAGE.equals(packageName)) {
            return UriHandoff.packageInfo((int) flags);
        }
        return mPackages.packageInfo(packageName, (int) flags);
    }

    @Override
    public ApplicationInfo getApplicationInfo(String packageName, long flags, int userId) {
        if (UriHandoff.PACKAGE.equals(packageName)) {
            return UriHandoff.applicationInfo();
        }
        return mPackages.applicationInfo(packageName, (int) flags);
    }

    @Override
    public ActivityInfo getActivityInfo(ComponentName className, long flags, int userId) {
        if (UriHandoff.component().equals(className)) {
            return UriHandoff.activityInfo(null);
        }
        return mPackages.activityInfo(className, (int) flags);
    }

    @Override
    public ActivityInfo getReceiverInfo(ComponentName className, long flags, int userId) {
        return mPackages.receiverInfo(className, (int) flags);
    }

    /**
     * No installer: packages are installed by Andruna from a file the user
     * chose, as Android answers for a package installed by adb (null),
     * unless the user set the app as installed from Google Play, or
     * Andruna's list names it with its signing certificate (ADR 0174):
     * then {@code com.android.vending}. An unknown package throws, as on
     * Android.
     */
    @Override
    public String getInstallerPackageName(String packageName) {
        if (packageName == null || mPackages.get(packageName) == null) {
            throw new IllegalArgumentException("Unknown package: " + packageName);
        }
        return mControl.installedFromPlay(packageName) ? InstallerSources.PLAY_STORE : null;
    }

    /**
     * The install source (ADR 0174). Set as installed from Google Play:
     * installing and initiating package {@code com.android.vending}, no
     * initiating signing info, originating package unchanged (none), no
     * update owner, {@code PACKAGE_SOURCE_STORE}. Otherwise no installer
     * and {@code PACKAGE_SOURCE_UNSPECIFIED}, as for a package installed
     * from a file. An unknown package throws, as on Android.
     */
    @Override
    public android.content.pm.InstallSourceInfo getInstallSourceInfo(String packageName,
            int userId) {
        if (packageName == null || mPackages.get(packageName) == null) {
            throw new IllegalArgumentException("Unknown package: " + packageName);
        }
        return installSourceInfo(mControl.installedFromPlay(packageName));
    }

    /** The answer of {@link #getInstallSourceInfo} for either state of the setting. */
    static android.content.pm.InstallSourceInfo installSourceInfo(boolean fromPlay) {
        if (fromPlay) {
            return new android.content.pm.InstallSourceInfo(InstallerSources.PLAY_STORE,
                    null /* initiatingPackageSigningInfo */, null /* originatingPackageName */,
                    InstallerSources.PLAY_STORE, null /* updateOwnerPackageName */,
                    android.content.pm.PackageInstaller.PACKAGE_SOURCE_STORE);
        }
        return new android.content.pm.InstallSourceInfo(null, null, null, null, null,
                android.content.pm.PackageInstaller.PACKAGE_SOURCE_UNSPECIFIED);
    }

    @Override
    public android.content.pm.IPackageInstaller getPackageInstaller() {
        return mInstaller;
    }

    @Override
    public android.content.pm.ServiceInfo getServiceInfo(ComponentName className, long flags,
            int userId) {
        return mPackages.serviceInfo(className, (int) flags);
    }

    @Override
    public int getComponentEnabledSetting(ComponentName componentName, int userId) {
        // The state an app set (setComponentEnabledSetting), else DEFAULT:
        // the manifest's.
        if (componentName == null || mPackages.get(componentName.getPackageName()) == null) {
            throw new IllegalArgumentException("Unknown component: " + componentName);
        }
        return mPackages.componentStates().get(Packages.USER, componentName.getPackageName(),
                componentName.getClassName());
    }

    /**
     * Sets a component's enabled state, as Android's setEnabledSettings
     * does for one component: the caller's own package, or any with
     * CHANGE_COMPONENT_ENABLED_STATE; kept in the system server's data
     * ({@link ComponentStates}) and honored by every query and launch
     * ({@link Packages}). Android kills the package's processes when
     * {@code DONT_KILL_APP} is not given; Andruna does not stop them yet
     * (counted, docs/plan/quality-debt.md), nor sends
     * {@code ACTION_PACKAGE_CHANGED}.
     */
    @Override
    public void setComponentEnabledSetting(ComponentName componentName, int newState, int flags,
            int userId, String callingPackage) {
        int uid = Binder.getCallingUid();
        if (newState < PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
                || newState > PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED) {
            throw new IllegalArgumentException("Invalid new component state: " + newState);
        }
        if (componentName == null) {
            throw new NullPointerException("componentName");
        }
        if (userId != Packages.USER && uid >= android.os.Process.FIRST_APPLICATION_UID) {
            throw new SecurityException("uid " + uid + " cannot set component states of user "
                    + userId);
        }
        String pkg = componentName.getPackageName();
        String cls = componentName.getClassName();
        boolean allowed = Permissions.check(
                android.Manifest.permission.CHANGE_COMPONENT_ENABLED_STATE, uid)
                == PackageManager.PERMISSION_GRANTED;
        String[] own = getPackagesForUid(uid);
        if (!allowed && (own == null || !java.util.Arrays.asList(own).contains(pkg))) {
            throw new SecurityException("Attempt to change component state; pid="
                    + Binder.getCallingPid() + ", uid=" + uid + ", component=" + componentName);
        }
        PackageParser.Package p = mPackages.get(pkg);
        if (p == null) {
            throw new IllegalArgumentException("Unknown component: " + componentName);
        }
        if (!allowed && PackageManager.APP_DETAILS_ACTIVITY_CLASS_NAME.equals(cls)) {
            throw new SecurityException("Cannot disable a system-generated component");
        }
        if (!hasComponent(p, cls)) {
            if (p.applicationInfo.targetSdkVersion >= android.os.Build.VERSION_CODES.JELLY_BEAN) {
                throw new IllegalArgumentException("Component class " + cls
                        + " does not exist in " + pkg);
            }
            Slog.w(TAG, "Failed setComponentEnabledSetting: component class " + cls
                    + " does not exist in " + pkg);
            return;
        }
        if (newState != PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
                && newState != PackageManager.COMPONENT_ENABLED_STATE_ENABLED
                && newState != PackageManager.COMPONENT_ENABLED_STATE_DISABLED) {
            // DISABLED_USER and DISABLED_UNTIL_USED are package states;
            // Android logs this and changes nothing.
            Slog.e(TAG, "Failed setComponentEnabledSetting: component " + pkg + "/" + cls
                    + " requested an invalid new component state: " + newState);
            return;
        }
        boolean changed;
        try {
            changed = mPackages.componentStates().set(Packages.USER, pkg, cls, newState);
        } catch (java.io.IOException e) {
            // The state holds until the system server ends.
            Slog.w(TAG, "cannot keep the state of " + componentName, e);
            changed = true;
        }
        if (changed && (flags & PackageManager.DONT_KILL_APP) == 0) {
            Missing.count(uid, NAME + ".setComponentEnabledSetting.killApp");
            Slog.w(TAG, componentName.flattenToShortString() + " changed without DONT_KILL_APP; "
                    + "the package's processes are not stopped");
        }
    }

    /** Whether {@code p} has a component (activity, alias, receiver, service, provider) {@code cls}. */
    private static boolean hasComponent(PackageParser.Package p, String cls) {
        for (PackageParser.Activity a : p.activities) {
            if (a.className.equals(cls)) {
                return true;
            }
        }
        for (PackageParser.Activity a : p.receivers) {
            if (a.className.equals(cls)) {
                return true;
            }
        }
        for (PackageParser.Service s : p.services) {
            if (s.className.equals(cls)) {
                return true;
            }
        }
        for (PackageParser.Provider pr : p.providers) {
            if (pr.className.equals(cls)) {
                return true;
            }
        }
        return false;
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentContentProviders(Intent intent,
            String resolvedType, long flags, int userId) {
        return new android.content.pm.ParceledListSlice<>(
                mPackages.queryProviders(intent, resolvedType, (int) flags));
    }

    /**
     * An app loaded dex files (BaseDexClassLoader's reporter). Android
     * records them for background dex optimization; Andruna compiles no
     * secondary dex files, so there is nothing to record.
     */
    @Override
    public void notifyDexLoad(String loadingPackageName,
            java.util.Map<String, String> classLoaderContextMap, String loaderIsa) {
    }
    @Override
    public ProviderInfo getProviderInfo(ComponentName className, long flags, int userId) {
        return mPackages.providerInfo(className, (int) flags);
    }

    @Override
    public ProviderInfo resolveContentProvider(String name, long flags, int userId) {
        return mPackages.resolveProvider(name, (int) flags);
    }

    @Override
    public android.content.pm.PackageInfoList getInstalledPackages(long flags,
            int userId) {
        List<PackageInfo> out = new java.util.ArrayList<>();
        for (String name : mPackages.names()) {
            PackageInfo pi = mPackages.packageInfo(name, (int) flags);
            if (pi != null) {
                out.add(pi);
            }
        }
        return new android.content.pm.PackageInfoList(out);
    }

    @Override
    public android.content.pm.ParceledListSlice<ApplicationInfo> getInstalledApplications(
            long flags, int userId) {
        List<ApplicationInfo> out = new java.util.ArrayList<>();
        for (String name : mPackages.names()) {
            ApplicationInfo ai = mPackages.applicationInfo(name, (int) flags);
            if (ai != null) {
                out.add(ai);
            }
        }
        return new android.content.pm.ParceledListSlice<>(out);
    }

    @Override
    public String[] getPackagesForUid(int uid) {
        if (uid == android.os.Process.SYSTEM_UID) {
            // The platform and the built-in WebView provider (ADR 0144).
            // And the system handler activity of ADR 0160.
            return WebViewPackage.installed()
                    ? new String[] {Packages.FRAMEWORK, WebViewPackage.NAME, UriHandoff.PACKAGE}
                    : new String[] {Packages.FRAMEWORK, UriHandoff.PACKAGE};
        }
        List<Control.Pkg> p = mControl.packagesForUid(uid);
        if (p.isEmpty()) {
            return null;
        }
        String[] out = new String[p.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = p.get(i).name;
        }
        return out;
    }

    @Override
    public String getNameForUid(int uid) {
        String[] p = getPackagesForUid(uid);
        return p != null && p.length > 0 ? p[0] : null;
    }

    @Override
    public ResolveInfo resolveIntent(Intent intent, String resolvedType, long flags, int userId) {
        if (UriHandoff.uriFor(intent) != null) {
            // What startActivity will do (ADR 0160): an Android activity
            // first, else Windows' handler, else nothing.
            int uid = Binder.getCallingUid();
            UriHandoff.Choice choice = UriHandoff.choose(mPackages, callerPackage(uid), uid,
                    intent);
            if (choice == null) {
                return null;
            }
            if (choice.app != null) {
                ResolveInfo ri = new ResolveInfo();
                ri.activityInfo = choice.app;
                return ri;
            }
            return UriHandoff.resolveInfo(choice.handler, intent, (int) flags);
        }
        ComponentName c = intent.getComponent();
        if (c == null && intent.getPackage() != null
                && Intent.ACTION_MAIN.equals(intent.getAction())
                && intent.hasCategory(Intent.CATEGORY_LAUNCHER)) {
            c = mPackages.resolve(intent.getPackage(), null);
        }
        if (c == null) {
            return null;
        }
        ActivityInfo ai = mPackages.activityInfo(c, (int) flags);
        if (ai == null) {
            return null;
        }
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = ai;
        return ri;
    }

    @Override
    public boolean hasSystemFeature(String name, int version) {
        // Only what Andruna backs (docs/spec/06-compatibility-policy.md,
        // rule 3): see SystemFeatures.
        return SystemFeatures.has(name, version);
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentServices(Intent intent,
            String resolvedType, long flags, int userId) {
        return new android.content.pm.ParceledListSlice<>(
                mPackages.query(intent, resolvedType, (int) flags, true, false));
    }

    @Override
    public ResolveInfo resolveService(Intent intent, String resolvedType, long flags,
            int userId) {
        List<ResolveInfo> r = mPackages.query(intent, resolvedType, (int) flags, true, false);
        return r.isEmpty() ? null : r.get(0);
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentActivities(Intent intent,
            String resolvedType, long flags, int userId) {
        boolean defaultOnly = (flags & android.content.pm.PackageManager.MATCH_DEFAULT_ONLY) != 0;
        List<ResolveInfo> out = mPackages.query(intent, resolvedType, (int) flags, false,
                defaultOnly);
        String uri = UriHandoff.uriFor(intent);
        if (uri != null) {
            // Windows' handler for the scheme, beside the apps, as a
            // phone's browser is listed beside apps (ADR 0160).
            int uid = Binder.getCallingUid();
            String handler = UriHandoff.handler(uri, callerPackage(uid), uid);
            if (handler != null) {
                out.add(UriHandoff.resolveInfo(handler, intent, (int) flags));
            }
        }
        return new android.content.pm.ParceledListSlice<>(out);
    }

    /** The calling app's package, or null for system callers. */
    private String callerPackage(int uid) {
        List<Control.Pkg> p = mControl.packagesForUid(uid);
        return p.isEmpty() ? null : p.get(0).name;
    }
}
