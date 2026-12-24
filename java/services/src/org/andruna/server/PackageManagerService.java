package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.FeatureInfo;
import android.content.pm.IPackageManager;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.PackageParser;
import android.content.pm.ProviderInfo;
import android.content.pm.ResolveInfo;
import android.content.pm.VersionedPackage;
import android.os.Binder;
import android.os.Parcel;
import android.os.ParcelableException;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIPackageManager;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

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
 * hasSystemFeature and getSystemAvailableFeatures (the features of
 * {@link SystemFeatures}), getSystemSharedLibraryNames and
 * getSystemSharedLibraryNamesAndPaths ({@link SharedLibraries}),
 * getComponentEnabledSetting and setComponentEnabledSetting
 * ({@link ComponentStates}), queryIntentContentProviders,
 * queryIntentReceivers, checkSignatures, checkUidSignatures,
 * hasSigningCertificate, hasUidSigningCertificate, isInstantApp (no
 * package is one), notifyDexLoad, getPackageUid, getPackageGids,
 * getTargetSdkVersion, getPackageInfoVersioned, queryContentProviders,
 * canPackageQuery, currentToCanonicalPackageNames,
 * canonicalToCurrentPackageNames,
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

    /** The installer of app sessions (ADR 0211). */
    PackageInstallerService installer() {
        return mInstaller;
    }
    private final EnabledSettings mEnabled;

    public PackageManagerService(Packages packages, Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mPackages = packages;
        mControl = control;
        mEnabled = new EnabledSettings(packages, control);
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
        if (InstallRules.PACKAGE.equals(packageName)) {
            return InstallRequests.packageInfo((int) flags);
        }
        return mPackages.packageInfo(packageName, (int) flags);
    }

    @Override
    public ApplicationInfo getApplicationInfo(String packageName, long flags, int userId) {
        if (UriHandoff.PACKAGE.equals(packageName)) {
            return UriHandoff.applicationInfo();
        }
        if (InstallRules.PACKAGE.equals(packageName)) {
            return InstallRequests.applicationInfo();
        }
        return mPackages.applicationInfo(packageName, (int) flags);
    }

    @Override
    public ActivityInfo getActivityInfo(ComponentName className, long flags, int userId) {
        if (UriHandoff.component().equals(className)) {
            return UriHandoff.activityInfo(null);
        }
        if (WindowsShare.component().equals(className)) {
            return WindowsShare.activityInfo();
        }
        if (InstallRequests.component().equals(className)) {
            return InstallRequests.activityInfo();
        }
        if (SpeechPackage.checkActivity().equals(className)) {
            return SpeechPackage.activityInfo();
        }
        return mPackages.activityInfo(className, (int) flags);
    }

    @Override
    public ActivityInfo getReceiverInfo(ComponentName className, long flags, int userId) {
        return mPackages.receiverInfo(className, (int) flags);
    }

    /**
     * The installer: {@code com.android.vending} when the user set the app
     * as installed from Google Play, or Andruna's list names it with its
     * signing certificate (ADR 0174); else the app that installed it, when
     * an app did (ADR 0211); else none, as Android answers for a package
     * installed by adb (Andruna installed it from a file the user chose).
     * An unknown package throws, as on Android.
     */
    @Override
    public String getInstallerPackageName(String packageName) {
        if (packageName == null || mPackages.get(packageName) == null) {
            throw new IllegalArgumentException("Unknown package: " + packageName);
        }
        return mControl.installedFromPlay(packageName) ? InstallerSources.PLAY_STORE
                : mControl.installerOf(packageName);
    }

    /**
     * Whether the calling app may ask to install apps (ADR 0211): it
     * requests REQUEST_INSTALL_PACKAGES and the user allowed it to install
     * other apps.
     */
    @Override
    public boolean canRequestPackageInstalls(String packageName, int userId) {
        int uid = Binder.getCallingUid();
        Control.Pkg p = mControl.pkg(packageName);
        if (p == null || (p.uid != uid && uid >= android.os.Process.FIRST_APPLICATION_UID)) {
            throw new SecurityException("uid " + uid + " is not " + packageName);
        }
        return p.ops.contains(android.app.AppOpsManager.OPSTR_REQUEST_INSTALL_PACKAGES);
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
        if (mControl.installedFromPlay(packageName)) {
            return installSourceInfo(true);
        }
        String installer = mControl.installerOf(packageName);
        if (installer != null) {
            // Installed by an app (ADR 0211): it initiated and installed it.
            return new android.content.pm.InstallSourceInfo(installer, null, null, installer,
                    null, android.content.pm.PackageInstaller.PACKAGE_SOURCE_UNSPECIFIED);
        }
        return installSourceInfo(false);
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
        if (SpeechPackage.service().equals(className)) {
            return SpeechPackage.serviceInfo();
        }
        return mPackages.serviceInfo(className, (int) flags);
    }

    // --- enabled states (EnabledSettings) -----------------------------------------

    @Override
    public int getComponentEnabledSetting(ComponentName componentName, int userId) {
        return mEnabled.get(componentName);
    }

    @Override
    public int getApplicationEnabledSetting(String packageName, int userId) {
        return mEnabled.get(packageName);
    }

    @Override
    public void setComponentEnabledSetting(ComponentName componentName, int newState, int flags,
            int userId, String callingPackage) {
        mEnabled.set(List.of(new PackageManager.ComponentEnabledSetting(componentName, newState,
                flags)), userId);
    }

    @Override
    public void setComponentEnabledSettings(List<PackageManager.ComponentEnabledSetting> settings,
            int userId, String callingPackage) {
        if (settings == null || settings.isEmpty()) {
            throw new IllegalArgumentException("The list of enabled settings is empty");
        }
        mEnabled.set(settings, userId);
    }

    @Override
    public void setApplicationEnabledSetting(String packageName, int newState, int flags,
            int userId, String callingPackage) {
        mEnabled.set(List.of(new PackageManager.ComponentEnabledSetting(packageName, newState,
                flags)), userId);
    }

    /** The enabled states, for the system server's wiring. */
    EnabledSettings enabledSettings() {
        return mEnabled;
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
                    ? new String[] {Packages.FRAMEWORK, WebViewPackage.NAME, UriHandoff.PACKAGE,
                        InstallRules.PACKAGE, SpeechPackage.NAME}
                    : new String[] {Packages.FRAMEWORK, UriHandoff.PACKAGE, InstallRules.PACKAGE,
                        SpeechPackage.NAME};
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
        if (Chooser.matches(intent)) {
            return Chooser.info(true);
        }
        if (InstallRequests.kind(intent, resolvedType) != InstallRules.NONE) {
            return InstallRequests.resolveInfo(intent, (int) flags);
        }
        if (AccountPicker.page(intent)) {
            return AccountPicker.info();
        }
        if (Pickers.action(intent) != 0) {
            return Pickers.info();
        }
        if (SpeechPackage.checksData(intent)) {
            return SpeechPackage.resolveCheck((int) flags);
        }
        if (PictureCapture.takes(intent)) {
            return PictureCapture.info();
        }
        intent = Chooser.implicit(intent);
        ComponentName c = intent.getComponent();
        if (c == null && intent.getPackage() != null
                && Intent.ACTION_MAIN.equals(intent.getAction())) {
            // The package's first activity of the category, as the queries
            // getLaunchIntentForPackage makes (INFO, then LAUNCHER) find it.
            if (intent.hasCategory(Intent.CATEGORY_INFO)) {
                c = mPackages.withCategory(intent.getPackage(), Intent.CATEGORY_INFO);
            } else if (intent.hasCategory(Intent.CATEGORY_LAUNCHER)) {
                c = mPackages.withCategory(intent.getPackage(), Intent.CATEGORY_LAUNCHER);
            }
        }
        if (c == null || Chooser.windows(c)) {
            // What startActivity will do: the one activity that handles it,
            // or Windows' handler (ADR 0160), or the question which one
            // (ADR 0187).
            int uid = Binder.getCallingUid();
            List<Chooser.Target> t = Chooser.targets(mPackages, callerPackage(uid), uid, intent,
                    resolvedType, (flags & PackageManager.MATCH_DEFAULT_ONLY) != 0, false);
            if (t.size() != 1) {
                return t.isEmpty() ? null : Chooser.info(false);
            }
            if (t.get(0).share()) {
                return WindowsShare.resolveInfo(intent, (int) flags);
            }
            if (t.get(0).app == null) {
                return UriHandoff.resolveInfo(t.get(0).handler, intent, (int) flags);
            }
            ResolveInfo ri = new ResolveInfo();
            ri.activityInfo = t.get(0).app;
            return ri;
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

    /**
     * The declared features and, as Android adds it, one without a name
     * that carries the OpenGL ES version (getDeviceConfigurationInfo's).
     */
    @Override
    public android.content.pm.ParceledListSlice<FeatureInfo> getSystemAvailableFeatures() {
        List<FeatureInfo> out = new ArrayList<>(SystemFeatures.declared().values());
        FeatureInfo gles = new FeatureInfo();
        gles.reqGlEsVersion = ActivityTaskManagerService.GL_ES_VERSION;
        out.add(gles);
        return new android.content.pm.ParceledListSlice<>(out);
    }

    /**
     * The built-in shared libraries ({@link SharedLibraries}). Android's
     * answer is never null on a device: it always has some, and apps (store
     * apps describing the device) use it without a check.
     */
    @Override
    public String[] getSystemSharedLibraryNames() {
        return new String[] {SharedLibraries.APACHE_HTTP};
    }

    @Override
    public Map<String, String> getSystemSharedLibraryNamesAndPaths() {
        Map<String, String> m = new HashMap<>();
        m.put(SharedLibraries.APACHE_HTTP, SharedLibraries.APACHE_HTTP_JAR);
        return m;
    }

    @Override
    public boolean isProtectedBroadcast(String actionName) {
        // The platform's <protected-broadcast> actions, those the activity
        // manager refuses from apps (Broadcasts.checkSender).
        return actionName != null
                && PlatformPermissions.get().protectedBroadcasts.contains(actionName);
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentServices(Intent intent,
            String resolvedType, long flags, int userId) {
        List<ResolveInfo> out = mPackages.query(intent, resolvedType, (int) flags, true, false);
        if (SpeechPackage.servedBy(intent)) {
            // The voices installed in Windows (ADR 0239).
            out.add(SpeechPackage.resolveService((int) flags));
        }
        return new android.content.pm.ParceledListSlice<>(out);
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentReceivers(Intent intent,
            String resolvedType, long flags, int userId) {
        return new android.content.pm.ParceledListSlice<>(
                mPackages.queryReceivers(intent, resolvedType, (int) flags));
    }

    // --- signing certificates ------------------------------------------------------

    /** Compares the certificates the two packages are presented with. */
    @Override
    public int checkSignatures(String pkg1, String pkg2, int userId) {
        if (mPackages.uid(pkg1) < 0 || mPackages.uid(pkg2) < 0) {
            return PackageManager.SIGNATURE_UNKNOWN_PACKAGE;
        }
        return compare(mPackages.signingDetails(pkg1), mPackages.signingDetails(pkg2));
    }

    @Override
    public int checkUidSignatures(int uid1, int uid2) {
        String[] p1 = getPackagesForUid(uid1);
        String[] p2 = getPackagesForUid(uid2);
        if (p1 == null || p2 == null) {
            return PackageManager.SIGNATURE_UNKNOWN_PACKAGE;
        }
        return compare(mPackages.signingDetails(p1[0]), mPackages.signingDetails(p2[0]));
    }

    /** PackageManagerServiceUtils.compareSignatures. */
    private static int compare(android.content.pm.SigningDetails a,
            android.content.pm.SigningDetails b) {
        android.content.pm.Signature[] s1 = a.getSignatures();
        android.content.pm.Signature[] s2 = b.getSignatures();
        if (s1 == null) {
            return s2 == null ? PackageManager.SIGNATURE_NEITHER_SIGNED
                    : PackageManager.SIGNATURE_FIRST_NOT_SIGNED;
        }
        if (s2 == null) {
            return PackageManager.SIGNATURE_SECOND_NOT_SIGNED;
        }
        return new java.util.HashSet<>(List.of(s1)).equals(new java.util.HashSet<>(List.of(s2)))
                ? PackageManager.SIGNATURE_MATCH : PackageManager.SIGNATURE_NO_MATCH;
    }

    /** As Android's: the certificate, or its SHA-256 digest, is one of the package's. */
    @Override
    public boolean hasSigningCertificate(String packageName, byte[] certificate, int type) {
        android.content.pm.SigningDetails d = mPackages.signingDetails(packageName);
        return switch (type) {
            case PackageManager.CERT_INPUT_RAW_X509 -> d.hasCertificate(certificate);
            case PackageManager.CERT_INPUT_SHA256 -> d.hasSha256Certificate(certificate);
            default -> false;
        };
    }

    @Override
    public boolean hasUidSigningCertificate(int uid, byte[] certificate, int type) {
        String[] p = getPackagesForUid(uid);
        return p != null && hasSigningCertificate(p[0], certificate, type);
    }

    @Override
    public boolean isInstantApp(String packageName, int userId) {
        return false;
    }

    @Override
    public ResolveInfo resolveService(Intent intent, String resolvedType, long flags,
            int userId) {
        List<ResolveInfo> r = mPackages.query(intent, resolvedType, (int) flags, true, false);
        return !r.isEmpty() ? r.get(0)
                : SpeechPackage.servedBy(intent) ? SpeechPackage.resolveService((int) flags) : null;
    }

    @Override
    public android.content.pm.ParceledListSlice queryIntentActivities(Intent intent,
            String resolvedType, long flags, int userId) {
        if (Chooser.matches(intent)) {
            return new android.content.pm.ParceledListSlice<>(List.of(Chooser.info(true)));
        }
        if (AccountPicker.page(intent)) {
            return new android.content.pm.ParceledListSlice<>(List.of(AccountPicker.info()));
        }
        if (InstallRequests.kind(intent, resolvedType) != InstallRules.NONE) {
            // What startActivity does with it (ADR 0211).
            return new android.content.pm.ParceledListSlice<>(
                    List.of(InstallRequests.resolveInfo(intent, (int) flags)));
        }
        if (PictureCapture.takes(intent)) {
            return new android.content.pm.ParceledListSlice<>(List.of(PictureCapture.info()));
        }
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
        if (Pickers.action(intent) != 0) {
            // First, as what startActivity does with it.
            out.add(0, Pickers.info());
        }
        if (SpeechPackage.checksData(intent)) {
            // First: it is the default engine (ADR 0239).
            out.add(0, SpeechPackage.resolveCheck((int) flags));
        }
        if (WindowsShare.takes(intent) && callerPackage(Binder.getCallingUid()) != null) {
            // For an app with a share sheet of its own (ADR 0229).
            out.add(WindowsShare.resolveInfo(intent, (int) flags));
        }
        return new android.content.pm.ParceledListSlice<>(out);
    }

    /** The calling app's package, or null for system callers. */
    private String callerPackage(int uid) {
        List<Control.Pkg> p = mControl.packagesForUid(uid);
        return p.isEmpty() ? null : p.get(0).name;
    }

    // --- single facts of a package -----------------------------------------------

    /** The uid getApplicationInfo gives; {@code INVALID_UID} for no installed package. */
    @Override
    public int getPackageUid(String packageName, long flags, int userId) {
        ApplicationInfo ai = getApplicationInfo(packageName, flags, userId);
        return ai != null ? ai.uid : Process.INVALID_UID;
    }

    /** None, as getPackageInfo's {@code gids}: no permission is a Linux group here. */
    @Override
    public int[] getPackageGids(String packageName, long flags, int userId) {
        return getApplicationInfo(packageName, flags, userId) != null ? new int[0] : null;
    }

    /** -1 for a package that is not installed, as Android. */
    @Override
    public int getTargetSdkVersion(String packageName) {
        ApplicationInfo ai = getApplicationInfo(packageName, 0, Packages.USER);
        return ai != null ? ai.targetSdkVersion : -1;
    }

    /**
     * The version code only chooses between the versions of a static shared
     * library, which cannot be installed; Android ignores it for an app.
     */
    @Override
    public PackageInfo getPackageInfoVersioned(VersionedPackage versionedPackage, long flags,
            int userId) {
        return getPackageInfo(versionedPackage.getPackageName(), flags, userId);
    }

    /**
     * The providers of a process of {@code uid}, or every one without a
     * process name, highest {@code initOrder} first.
     */
    @Override
    public android.content.pm.ParceledListSlice queryContentProviders(String processName, int uid,
            long flags, String metaDataKey) {
        return new android.content.pm.ParceledListSlice<>(
                mPackages.contentProviders(processName, uid, (int) flags, metaDataKey));
    }

    /**
     * Every installed package sees every other one (no answer of this
     * service depends on the caller's {@code <queries>}).
     */
    @Override
    public boolean[] canPackageQuery(String sourcePackageName, String[] targetPackageNames,
            int userId) {
        boolean known = getPackageUid(sourcePackageName, 0, userId) >= 0;
        for (String target : targetPackageNames) {
            known &= getPackageUid(target, 0, userId) >= 0;
        }
        if (!known) {
            throw new ParcelableException(new PackageManager.NameNotFoundException("Package(s) "
                    + sourcePackageName + " and/or " + Arrays.toString(targetPackageNames)
                    + " not found."));
        }
        boolean[] out = new boolean[targetPackageNames.length];
        Arrays.fill(out, true);
        return out;
    }

    /** A package has another name only after a system update renamed it: none has. */
    @Override
    public String[] currentToCanonicalPackageNames(String[] names) {
        return names;
    }

    @Override
    public String[] canonicalToCurrentPackageNames(String[] names) {
        return names;
    }
}
