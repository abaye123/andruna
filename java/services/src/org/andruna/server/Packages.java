package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.ComponentInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.PackageParser;
import android.content.pm.ProviderInfo;
import android.content.pm.SharedLibraryInfo;
import android.content.pm.VersionedPackage;
import android.content.pm.overlay.OverlayPaths;
import android.content.pm.pkg.FrameworkPackageUserState;
import android.os.Build;
import android.os.Process;
import android.util.Slog;

import java.io.File;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * The installed packages as the framework sees them: each package's base
 * APK and splits parsed with the framework's own parser (PackageParser),
 * with Andruna's paths and the uid andruna-pkg assigned (sysd's control lines). Package code is at
 * {@code /data/app/<package>} in every process (sysd mounts the package's
 * code directory there), data at {@code /data/user/0/<package>} and
 * {@code /data/user_de/0/<package>}.
 */
public final class Packages {
    private static final String TAG = "AndrunaPackages";
    public static final String FRAMEWORK = "android";
    public static final String FRAMEWORK_RES = "/system/framework/framework-res.apk";
    public static final int USER = 0;

    private final Control mControl;
    private final Map<String, PackageParser.Package> mParsed = new HashMap<>();
    private volatile ComponentStates mStates = new ComponentStates(null);

    public Packages(Control control) {
        mControl = control;
    }

    /** The component enabled states apps set (setComponentEnabledSetting). */
    public void setComponentStates(ComponentStates states) {
        mStates = states;
    }

    public ComponentStates componentStates() {
        return mStates;
    }

    /**
     * The user state of {@code pkg} the framework's parser reads: the
     * package's own state and the components set enabled or disabled;
     * everything else is the default state of an installed package.
     */
    FrameworkPackageUserState userState(String pkg) {
        ComponentStates s = mStates;
        return new UserState(s.getPackage(USER, pkg),
                s.classes(USER, pkg, ComponentStates.ENABLED),
                s.classes(USER, pkg, ComponentStates.DISABLED));
    }

    /**
     * Whether {@code info} (the parser's, of {@code pkg}) is enabled for a
     * query with {@code flags}: its set state, else its manifest's, and
     * always with MATCH_DISABLED_COMPONENTS, as PackageManager matches.
     */
    boolean enabled(String pkg, ComponentInfo info, int flags) {
        boolean appEnabled = info.applicationInfo == null || info.applicationInfo.enabled;
        return PackageParser.isEnabled(userState(pkg), appEnabled, info.enabled, info.name,
                flags);
    }

    /** A package's user state with its own and its component states set. */
    private static final class UserState implements FrameworkPackageUserState {
        private final int mState;
        private final Set<String> mEnabled;
        private final Set<String> mDisabled;

        UserState(int state, Set<String> enabled, Set<String> disabled) {
            mState = state;
            mEnabled = enabled;
            mDisabled = disabled;
        }

        @Override
        public Set<String> getEnabledComponents() {
            return mEnabled;
        }

        @Override
        public Set<String> getDisabledComponents() {
            return mDisabled;
        }

        @Override
        public boolean isComponentEnabled(String componentName) {
            return mEnabled.contains(componentName);
        }

        @Override
        public boolean isComponentDisabled(String componentName) {
            return mDisabled.contains(componentName);
        }

        @Override
        public OverlayPaths getAllOverlayPaths() {
            return DEFAULT.getAllOverlayPaths();
        }

        @Override
        public long getCeDataInode() {
            return DEFAULT.getCeDataInode();
        }

        @Override
        public int getDistractionFlags() {
            return DEFAULT.getDistractionFlags();
        }

        @Override
        public int getEnabledState() {
            return mState;
        }

        @Override
        public String getHarmfulAppWarning() {
            return DEFAULT.getHarmfulAppWarning();
        }

        @Override
        public int getInstallReason() {
            return DEFAULT.getInstallReason();
        }

        @Override
        public String getLastDisableAppCaller() {
            return DEFAULT.getLastDisableAppCaller();
        }

        @Override
        public OverlayPaths getOverlayPaths() {
            return DEFAULT.getOverlayPaths();
        }

        @Override
        public Map<String, OverlayPaths> getSharedLibraryOverlayPaths() {
            return DEFAULT.getSharedLibraryOverlayPaths();
        }

        @Override
        public int getUninstallReason() {
            return DEFAULT.getUninstallReason();
        }

        @Override
        public boolean isHidden() {
            return DEFAULT.isHidden();
        }

        @Override
        public boolean isInstalled() {
            return DEFAULT.isInstalled();
        }

        @Override
        public boolean isInstantApp() {
            return DEFAULT.isInstantApp();
        }

        @Override
        public boolean isNotLaunched() {
            return DEFAULT.isNotLaunched();
        }

        @Override
        public boolean isStopped() {
            return DEFAULT.isStopped();
        }

        @Override
        public boolean isSuspended() {
            return DEFAULT.isSuspended();
        }

        @Override
        public boolean isVirtualPreload() {
            return DEFAULT.isVirtualPreload();
        }

        @Override
        public String getSplashScreenTheme() {
            return DEFAULT.getSplashScreenTheme();
        }
    }

    public static String codeDir(String pkg) {
        return "/data/app/" + pkg;
    }

    /**
     * The ABI directory name of this machine's native code: the first of
     * the 64-bit ABI list (on x64 the list is x86_64, arm64-v8a, the second
     * translated; ADR 0223).
     */
    public static String abi() {
        return Build.SUPPORTED_64_BIT_ABIS.length > 0 ? Build.SUPPORTED_64_BIT_ABIS[0] : "x86_64";
    }

    /** Cached primary ABIs ("" for a package without native code). */
    private final Map<String, String> mAbis = new HashMap<>();

    /**
     * The ABI of the package's native libraries, the one andruna-pkg
     * installed: the first installable ABI with libraries under
     * {@code lib/<abi>/} in the base APK or a split; null without native
     * code.
     */
    synchronized String primaryAbi(String name, ApplicationInfo ai) {
        String cached = mAbis.get(name);
        if (cached != null) {
            return cached.isEmpty() ? null : cached;
        }
        List<String> apks = new ArrayList<>();
        apks.add(ai.sourceDir);
        if (ai.splitSourceDirs != null) {
            Collections.addAll(apks, ai.splitSourceDirs);
        }
        String primary = NativeAbi.primary(apks, abi(),
                (apk, e) -> Slog.w(TAG, "cannot read " + apk, e));
        String found = primary != null ? primary : "";
        mAbis.put(name, found);
        return found.isEmpty() ? null : found;
    }

    /** What sysd found about {@code name}'s web links (ADR 0249), or null. */
    DomainRules.Links links(String name) {
        return mControl.links(name);
    }

    /** The parsed package, or null when it is not known or not parsable. */
    public synchronized PackageParser.Package get(String name) {
        PackageParser.Package p = mParsed.get(name);
        if (p != null) {
            return p;
        }
        // The platform package is not parsed: the legacy PackageParser
        // refuses framework-res's manifest (its permissions use protection
        // levels it does not know), so PlatformPackage and
        // PlatformPermissions describe it.
        if (FRAMEWORK.equals(name) || mControl.pkg(name) == null) {
            return null;
        }
        // An app is parsed from its code directory, the base APK with every
        // installed split, as Android's package manager parses it: the
        // splits' names, paths and components are part of the package.
        String apk = codeDir(name);
        try {
            p = new PackageParser().parsePackage(new File(apk), 0);
        } catch (PackageParser.PackageParserException e) {
            Slog.w(TAG, "cannot parse " + apk, e);
            return null;
        }
        NativeServices.mark(p);
        mParsed.put(name, p);
        return p;
    }

    /**
     * Forgets what was read from {@code name}'s APKs: they were replaced by
     * an install or removed ({@code package-changed}, {@code package-reset
     * ... removed}). The next query reads the files there are then.
     */
    public synchronized void forget(String name) {
        mParsed.remove(name);
        mAbis.remove(name);
        mUnsigned.remove(name);
        mMainProcesses.remove(name);
    }

    private final Map<String, ProcessKey> mMainProcesses =
            new java.util.concurrent.ConcurrentHashMap<>();

    /**
     * The package's main process (ADR 0262): the name its manifest gives the
     * application, by default the package's.
     */
    public ProcessKey mainProcess(String name) {
        ProcessKey known = mMainProcesses.get(name);
        if (known != null) {
            return known;
        }
        synchronized (this) {
            // Together: an update forgets what was read before it.
            ApplicationInfo ai = applicationInfo(name, 0);
            if (ai == null || ai.processName == null) {
                return new ProcessKey(name, name);
            }
            ProcessKey key = new ProcessKey(name, ai.processName);
            mMainProcesses.put(name, key);
            return key;
        }
    }

    /**
     * The process the component {@code info} runs in (ADR 0262): the one its
     * manifest names, by default the main one; an isolated service has one
     * of its own ({@link ServiceNames}). Activities run in the main one
     * while sysd's own process has the windows ({@link #setOwnWindows}).
     */
    ProcessKey process(ComponentInfo info) {
        return process(info, null);
    }

    /** {@link #process(ComponentInfo)} for the {@code instance} of an isolated service, or null. */
    ProcessKey process(ComponentInfo info, String instance) {
        ProcessKey main = mainProcess(info.packageName);
        boolean noWindow = info instanceof ActivityInfo && !mOwnWindows
                && !isReceiver((ActivityInfo) info);
        ProcessKey named = info.processName == null || noWindow ? main
                : new ProcessKey(info.packageName, info.processName);
        return isolated(info) ? new ProcessKey(info.packageName,
                ServiceNames.process(named.processName, info.name, instance)) : named;
    }

    /** Whether {@code info} is a service that runs isolated from its app. */
    static boolean isolated(ComponentInfo info) {
        return info instanceof android.content.pm.ServiceInfo
                && (((android.content.pm.ServiceInfo) info).flags
                        & android.content.pm.ServiceInfo.FLAG_ISOLATED_PROCESS) != 0;
    }

    /**
     * Whether {@code process} is that of an isolated service of its package,
     * and no other component is to run there: a manifest can give an
     * activity the name such a process has, and the service must not run
     * beside it, with the app's uid and data.
     */
    boolean isIsolated(ProcessKey process) {
        PackageParser.Package p = get(process.packageName);
        return p != null && p.services.stream().anyMatch(s -> isolated(s.info)
                && ServiceNames.isProcess(process(s.info).processName, process.processName))
                && !process.equals(mainProcess(process.packageName))
                && p.activities.stream().noneMatch(a -> process.equals(process(a.info)))
                && p.receivers.stream().noneMatch(a -> process.equals(process(a.info)))
                && p.providers.stream().noneMatch(a -> process.equals(process(a.info)))
                && p.services.stream().noneMatch(
                        s -> !isolated(s.info) && process.equals(process(s.info)));
    }

    /** Whether {@code info}, of an activity or a receiver, is a receiver's. */
    private boolean isReceiver(ActivityInfo info) {
        PackageParser.Package p = get(info.packageName);
        return p != null && p.receivers.stream().anyMatch(r -> r.info.name.equals(info.name));
    }

    /** Whether each app process has a window of its own (ADR 0172). */
    private volatile boolean mOwnWindows = true;

    void setOwnWindows(boolean own) {
        mOwnWindows = own;
    }

    /**
     * Whether a component of the package runs in {@code process}, which is
     * not its main one.
     */
    boolean hasProcess(ProcessKey process) {
        PackageParser.Package p = get(process.packageName);
        if (p == null) {
            return false;
        }
        return p.activities.stream().anyMatch(a -> process.equals(process(a.info)))
                || p.services.stream().anyMatch(s -> process.equals(process(s.info)))
                || p.receivers.stream().anyMatch(r -> process.equals(process(r.info)))
                || p.providers.stream().anyMatch(r -> process.equals(process(r.info)));
    }

    /** Waits until every installed package is known; before, {@link #uid} has some missing. */
    void awaitKnown() {
        mControl.awaitPackages();
    }

    /**
     * Identifies the state of {@code name}'s APKs (their names, sizes and
     * times); null when there are none.
     */
    String stamp(String name) {
        File[] files = new File(codeDir(name)).listFiles((d, f) -> f.endsWith(".apk"));
        if (files == null || files.length == 0) {
            return null;
        }
        java.util.Arrays.sort(files);
        StringBuilder b = new StringBuilder();
        for (File f : files) {
            b.append(f.getName().replaceAll("\\s", "_")).append(':').append(f.length())
                    .append(':').append(f.lastModified()).append(';');
        }
        return b.toString();
    }

    /** The installed packages that run as {@code uid}. */
    List<String> namesOf(int uid) {
        List<String> names = new ArrayList<>();
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            names.add(p.name);
        }
        return names;
    }

    public int uid(String name) {
        if (FRAMEWORK.equals(name)) {
            return Process.SYSTEM_UID;
        }
        if (WebViewPackage.NAME.equals(name)) {
            return WebViewPackage.installed() ? Process.SYSTEM_UID : -1;
        }
        if (SpeechPackage.NAME.equals(name)) {
            return Process.SYSTEM_UID;
        }
        Control.Pkg k = mControl.pkg(name);
        return k != null ? k.uid : -1;
    }

    /** Fills Andruna's paths and the uid into {@code ai} (a copy of the parser's). */
    void fix(ApplicationInfo ai) {
        if (ai == null) {
            return;
        }
        String name = ai.packageName;
        ai.uid = uid(name);
        if (FRAMEWORK.equals(name)) {
            ai.sourceDir = FRAMEWORK_RES;
            ai.publicSourceDir = FRAMEWORK_RES;
            ai.dataDir = "/data/system";
            ai.credentialProtectedDataDir = "/data/system";
            ai.deviceProtectedDataDir = "/data/system";
            return;
        }
        String code = codeDir(name);
        ai.sourceDir = code + "/base.apk";
        ai.publicSourceDir = ai.sourceDir;
        // The splits' files, in the order of ai.splitNames: the class loader
        // takes code and native libraries from them, the resources theirs.
        PackageParser.Package parsed = get(name);
        if (parsed != null && parsed.splitCodePaths != null) {
            ai.splitSourceDirs = parsed.splitCodePaths.clone();
            ai.splitPublicSourceDirs = ai.splitSourceDirs;
        }
        // As Android's package manager: the native library directory is
        // lib/<instruction set> of the app's ABI (extracted there when
        // extractNativeLibs is true; otherwise the class loader also loads
        // from <apk>!/lib/<abi>), primaryCpuAbi null without native code.
        String primary = primaryAbi(name, ai);
        ai.primaryCpuAbi = primary;
        ai.nativeLibraryRootDir = code + "/lib";
        ai.nativeLibraryDir = code + "/lib/"
                + NativeAbi.instructionSet(primary != null ? primary : abi());
        ai.sharedLibraryFiles = sharedLibraryFiles(parsed, ai.targetSdkVersion);
        // The app's class loader takes a jar library from sharedLibraryInfos
        // (a parent loader per library); LoadedApk reads only .apk entries
        // of sharedLibraryFiles, so the jar alone was never on the path.
        ai.sharedLibraryInfos = sharedLibraryInfos(ai.sharedLibraryFiles);
        ai.dataDir = "/data/user/" + USER + "/" + name;
        ai.credentialProtectedDataDir = ai.dataDir;
        ai.deviceProtectedDataDir = "/data/user_de/" + USER + "/" + name;
        if (ai.processName == null) {
            ai.processName = name;
        }
    }

    /** The shared library jars on the app's class path ({@link SharedLibraries}). */
    static String[] sharedLibraryFiles(PackageParser.Package p, int targetSdk) {
        return p == null ? SharedLibraries.files(null, null, targetSdk)
                : SharedLibraries.files(p.usesLibraries, p.usesOptionalLibraries, targetSdk);
    }

    /**
     * The built-in libraries of {@code files} as Android's package manager
     * describes them (declared by the platform package, version undefined);
     * null without any, as Android leaves it.
     */
    static List<SharedLibraryInfo> sharedLibraryInfos(String[] files) {
        if (files == null) {
            return null;
        }
        List<SharedLibraryInfo> infos = new ArrayList<>();
        for (String f : files) {
            if (SharedLibraries.APACHE_HTTP_JAR.equals(f)) {
                infos.add(new SharedLibraryInfo(f, null, null, SharedLibraries.APACHE_HTTP,
                        SharedLibraryInfo.VERSION_UNDEFINED, SharedLibraryInfo.TYPE_BUILTIN,
                        new VersionedPackage(FRAMEWORK, 0L), null, null, false));
            }
        }
        return infos.isEmpty() ? null : infos;
    }

    public ApplicationInfo applicationInfo(String name, int flags) {
        if (FRAMEWORK.equals(name)) {
            return PlatformPackage.applicationInfo();
        }
        if (WebViewPackage.NAME.equals(name)) {
            // The built-in WebView provider, while WebView2 is installed (ADR 0144).
            return WebViewPackage.installed() ? WebViewPackage.applicationInfo() : null;
        }
        if (SpeechPackage.NAME.equals(name)) {
            // The text to speech engine (ADR 0239).
            return SpeechPackage.applicationInfo();
        }
        PackageParser.Package p = get(name);
        if (p == null) {
            return null;
        }
        ApplicationInfo ai = new ApplicationInfo(PackageParser.generateApplicationInfo(
                p, flags, userState(name), USER));
        fix(ai);
        return ai;
    }

    public PackageInfo packageInfo(String name, int flags) {
        if (FRAMEWORK.equals(name)) {
            return PlatformPackage.packageInfo(flags);
        }
        if (WebViewPackage.NAME.equals(name)) {
            String version = WebViewPackage.version();
            return version != null ? WebViewPackage.packageInfo(version, flags) : null;
        }
        if (SpeechPackage.NAME.equals(name)) {
            return SpeechPackage.packageInfo(flags);
        }
        PackageParser.Package p = get(name);
        if (p == null) {
            return null;
        }
        if ((flags & (PackageManager.GET_SIGNATURES | PackageManager.GET_SIGNING_CERTIFICATES))
                != 0) {
            collectSignatures(name, p);
        }
        // Which of the requested permissions it holds
        // (requestedPermissionsFlags).
        Control.Pkg held = (flags & PackageManager.GET_PERMISSIONS) != 0
                ? mControl.pkg(name) : null;
        PackageInfo pi = PackageParser.generatePackageInfo(p, new int[0], flags, 0, 0,
                held != null ? new android.util.ArraySet<>(held.granted)
                        : Collections.emptySet(), userState(name), USER);
        if (pi == null) {
            return null;
        }
        if (pi.applicationInfo == null) {
            pi.applicationInfo = applicationInfo(name, flags);
        } else {
            fix(pi.applicationInfo);
        }
        if (pi.activities != null) {
            for (ActivityInfo a : pi.activities) {
                a.applicationInfo = pi.applicationInfo;
            }
        }
        // microG, and microG only: Google's public certificate (ADR 0179).
        if (MicrogSignature.applies(name, mControl.signers(name))) {
            signAsGoogle(pi, flags);
        }
        return pi;
    }

    /** The packages whose certificates could not be read: not tried again. */
    private final java.util.Set<String> mUnsigned = new java.util.HashSet<>();

    /**
     * Reads the signing certificates of {@code p}'s APKs into it, once.
     * andruna-pkg verified the signatures when it installed the package
     * (and every split's signer), so the files are trusted as Android
     * trusts the ones it installed: the certificates are read without
     * verifying the contents again.
     */
    private synchronized void collectSignatures(String name, PackageParser.Package p) {
        if (p.mSigningDetails != PackageParser.SigningDetails.UNKNOWN || mUnsigned.contains(name)) {
            return;
        }
        try {
            PackageParser.collectCertificates(p, true /* skipVerify */);
        } catch (PackageParser.PackageParserException e) {
            mUnsigned.add(name);
            Slog.w(TAG, "cannot read the signing certificates of " + name, e);
        }
    }

    /**
     * The signing certificates {@code name} is presented with, as
     * getPackageInfo gives them: the package's own, the platform's for the
     * system packages, Google's public one for microG. UNKNOWN for a
     * package that is not installed or whose certificates cannot be read.
     */
    android.content.pm.SigningDetails signingDetails(String name) {
        PackageInfo pi = name != null
                ? packageInfo(name, PackageManager.GET_SIGNING_CERTIFICATES) : null;
        return pi != null && pi.signingInfo != null ? pi.signingInfo.getSigningDetails()
                : android.content.pm.SigningDetails.UNKNOWN;
    }

    /**
     * Whether {@code name} is on the system's power-save allowlist, as the
     * {@code allow-in-power-save} entries of a device's system config put
     * the services it ships there (ADR 0218): Andruna's system packages,
     * microG's Google Play services and Companion (ADR 0178), known by
     * microG's certificate as for its signature (ADR 0179). A package of
     * those names signed by another key is not.
     */
    boolean onSystemPowerSaveAllowlist(String name) {
        return MicrogSignature.applies(name, mControl.signers(name));
    }

    /** Google's public certificate in {@code pi}, as {@code flags} ask for it. */
    private static void signAsGoogle(PackageInfo pi, int flags) {
        android.content.pm.Signature sig =
                new android.content.pm.Signature(MicrogSignature.googleCertificate());
        if ((flags & android.content.pm.PackageManager.GET_SIGNATURES) != 0) {
            pi.signatures = new android.content.pm.Signature[] {sig};
        }
        if ((flags & android.content.pm.PackageManager.GET_SIGNING_CERTIFICATES) != 0) {
            pi.signingInfo = new android.content.pm.SigningInfo(
                    new android.content.pm.SigningDetails(
                            new android.content.pm.Signature[] {sig},
                            android.content.pm.SigningDetails.SignatureSchemeVersion
                                    .SIGNING_BLOCK_V3,
                            null, null));
        }
    }

    /**
     * The activity of {@code pkg} an intent starts: its explicit component
     * when that is in {@code pkg}, else the first activity of {@code pkg}
     * whose intent filters match (with CATEGORY_DEFAULT, as for every
     * implicit startActivity), or null. An alias starts its target.
     */
    public ActivityInfo resolveActivity(String pkg, Intent intent) {
        PackageParser.Package p = get(pkg);
        if (p == null || intent == null) {
            return null;
        }
        ComponentName cn = intent.getComponent();
        if (cn != null) {
            if (!pkg.equals(cn.getPackageName())) {
                return null;
            }
            return target(activityInfo(cn, 0));
        }
        if (intent.getPackage() != null && !pkg.equals(intent.getPackage())) {
            return null;
        }
        java.util.Set<String> categories = new java.util.HashSet<>();
        if (intent.getCategories() != null) {
            categories.addAll(intent.getCategories());
        }
        categories.add(Intent.CATEGORY_DEFAULT);
        for (PackageParser.Activity a : p.activities) {
            if (!enabled(pkg, a.info, 0)) {
                continue;
            }
            for (PackageParser.ActivityIntentInfo f : a.intents) {
                if (f.match(intent.getAction(), intent.getType(), intent.getScheme(),
                        intent.getData(), categories, TAG) >= 0) {
                    return target(activityInfo(new ComponentName(pkg, a.info.name), 0));
                }
            }
        }
        return null;
    }

    /**
     * The activity of {@code pkg} a link from outside Android may start
     * (ADR 0199), or null: enabled, exported, without a permission, with a
     * filter for {@code ACTION_VIEW} of {@code uri} that has
     * {@code CATEGORY_BROWSABLE} and {@code CATEGORY_DEFAULT}. Of several
     * the one whose filter says most about the URI, then the first in the
     * manifest. An alias starts its target; the alias's attributes decide.
     */
    ActivityInfo linkActivity(String pkg, android.net.Uri uri) {
        PackageParser.Package p = get(pkg);
        if (p == null) {
            return null;
        }
        java.util.Set<String> categories = java.util.Set.of(Intent.CATEGORY_BROWSABLE,
                Intent.CATEGORY_DEFAULT);
        String best = null;
        int bestMatch = -1;
        for (PackageParser.Activity a : p.activities) {
            if (!a.info.exported || a.info.permission != null || !enabled(pkg, a.info, 0)) {
                continue;
            }
            for (PackageParser.ActivityIntentInfo f : a.intents) {
                int match = f.match(Intent.ACTION_VIEW, null, uri.getScheme(), uri, categories,
                        TAG);
                if (match > bestMatch) {
                    best = a.info.name;
                    bestMatch = match;
                }
            }
        }
        return best != null ? target(activityInfo(new ComponentName(pkg, best), 0)) : null;
    }

    /** The activity an alias names, or {@code info} itself. */
    private ActivityInfo target(ActivityInfo info) {
        if (info == null || info.targetActivity == null) {
            return info;
        }
        // The alias's state decides; its target is started whatever its own.
        ActivityInfo a = activityInfo(new ComponentName(info.packageName, info.targetActivity),
                PackageManager.MATCH_DISABLED_COMPONENTS);
        if (a != null) {
            a.exported = info.exported;
            a.permission = info.permission;
        }
        return a;
    }

    /** The activity of {@code component}, or null. */
    public ActivityInfo activityInfo(ComponentName component, int flags) {
        PackageParser.Package p = get(component.getPackageName());
        if (p == null) {
            return null;
        }
        for (PackageParser.Activity a : p.activities) {
            if (a.info.name.equals(component.getClassName())) {
                if (!enabled(component.getPackageName(), a.info, flags)) {
                    return null;
                }
                ActivityInfo ai = PackageParser.generateActivityInfo(a, flags,
                        FrameworkPackageUserState.DEFAULT, USER);
                if (ai == null) {
                    return null;
                }
                ai = new ActivityInfo(ai);
                ai.applicationInfo = applicationInfo(component.getPackageName(), flags);
                return ai;
            }
        }
        return null;
    }

    /** The broadcast receiver of {@code component}, or null. */
    public ActivityInfo receiverInfo(ComponentName component, int flags) {
        PackageParser.Package p = get(component.getPackageName());
        if (p == null) {
            return null;
        }
        for (PackageParser.Activity r : p.receivers) {
            if (r.info.name.equals(component.getClassName())) {
                if (!enabled(component.getPackageName(), r.info, flags)) {
                    return null;
                }
                ActivityInfo ai = PackageParser.generateActivityInfo(r, flags,
                        FrameworkPackageUserState.DEFAULT, USER);
                if (ai == null) {
                    return null;
                }
                ai = new ActivityInfo(ai);
                ai.applicationInfo = applicationInfo(component.getPackageName(), flags);
                return ai;
            }
        }
        return null;
    }

    /**
     * The activity {@code name} names in {@code pkg} ({@code .Main},
     * {@code Main} or a full class name), or, when {@code name} is null,
     * the activity a launch by package opens: the first MAIN/INFO activity,
     * else the first MAIN/LAUNCHER one, as
     * {@code PackageManager.getLaunchIntentForPackage} picks it.
     */
    public ComponentName resolve(String pkg, String name) {
        if (name != null) {
            return named(pkg, name);
        }
        ComponentName info = withCategory(pkg, Intent.CATEGORY_INFO);
        return info != null ? info : withCategory(pkg, Intent.CATEGORY_LAUNCHER);
    }

    /**
     * The category of the intent that opens {@code cn}, which
     * {@link #resolve}{@code (pkg, null)} picked: INFO or LAUNCHER.
     */
    public String launchCategory(ComponentName cn) {
        return cn.equals(withCategory(cn.getPackageName(), Intent.CATEGORY_INFO))
                ? Intent.CATEGORY_INFO : Intent.CATEGORY_LAUNCHER;
    }

    /** The first enabled activity of {@code pkg} with a MAIN filter of {@code category}. */
    public ComponentName withCategory(String pkg, String category) {
        PackageParser.Package p = get(pkg);
        if (p == null) {
            return null;
        }
        for (PackageParser.Activity a : p.activities) {
            if (!enabled(pkg, a.info, 0)) {
                // A launcher activity (or alias) the app disabled is not
                // launchable, as the launcher no longer lists it.
                continue;
            }
            for (PackageParser.ActivityIntentInfo f : a.intents) {
                if (f.hasAction(Intent.ACTION_MAIN) && f.hasCategory(category)) {
                    return new ComponentName(pkg, a.info.name);
                }
            }
        }
        return null;
    }

    private ComponentName named(String pkg, String name) {
        PackageParser.Package p = get(pkg);
        if (p == null) {
            return null;
        }
        String cls = name.startsWith(".") ? pkg + name
                : name.contains(".") ? name : pkg + "." + name;
        for (PackageParser.Activity a : p.activities) {
            if (a.info.name.equals(cls)) {
                return new ComponentName(pkg, cls);
            }
        }
        return null;
    }

    /**
     * The provider with {@code authority} among the packages sysd
     * announced, or null (as PackageManager answers for an authority no
     * installed package provides).
     */
    public ProviderInfo resolveProvider(String authority, int flags) {
        if (authority == null) {
            return null;
        }
        for (String name : mControl.packageNames()) {
            PackageParser.Package p = get(name);
            if (p == null) {
                continue;
            }
            for (PackageParser.Provider pr : p.providers) {
                if (pr.info.authority == null || !enabled(name, pr.info, flags)) {
                    continue;
                }
                for (String a : pr.info.authority.split(";")) {
                    if (a.equals(authority)) {
                        return provider(pr, flags, applicationInfo(name, flags));
                    }
                }
            }
        }
        return null;
    }

    /** The names of the packages sysd announced (every installed one). */
    public List<String> names() {
        return mControl.packageNames();
    }

    /** The service of {@code component}, with Andruna's paths, or null. */
    public android.content.pm.ServiceInfo serviceInfo(ComponentName component, int flags) {
        PackageParser.Package p = get(component.getPackageName());
        if (p == null) {
            return null;
        }
        for (PackageParser.Service s : p.services) {
            if (s.info.name.equals(component.getClassName())) {
                if (!enabled(component.getPackageName(), s.info, flags)) {
                    return null;
                }
                android.content.pm.ServiceInfo si = PackageParser.generateServiceInfo(s, flags,
                        FrameworkPackageUserState.DEFAULT, USER);
                if (si == null) {
                    return null;
                }
                si = new android.content.pm.ServiceInfo(si);
                si.applicationInfo = applicationInfo(component.getPackageName(), flags);
                return si;
            }
        }
        return null;
    }
    /** The provider of {@code component}, or null. */
    public ProviderInfo providerInfo(ComponentName component, int flags) {
        PackageParser.Package p = get(component.getPackageName());
        if (p == null) {
            return null;
        }
        for (PackageParser.Provider pr : p.providers) {
            if (pr.info.name.equals(component.getClassName())) {
                if (!enabled(component.getPackageName(), pr.info, flags)) {
                    return null;
                }
                return provider(pr, flags, applicationInfo(component.getPackageName(), flags));
            }
        }
        return null;
    }

    /**
     * The providers of {@code ai}'s package that run in its process
     * {@code processName}, which bindApplication installs before
     * Application.onCreate (as
     * ActivityManagerService's generateApplicationProvidersLocked), highest
     * {@code initOrder} first as the package manager sorts them
     * ({@link ProviderOrder}).
     */
    public List<ProviderInfo> processProviders(ApplicationInfo ai, String processName,
            int flags) {
        List<ProviderInfo> out = new ArrayList<>();
        PackageParser.Package p = get(ai.packageName);
        if (p == null) {
            return out;
        }
        for (PackageParser.Provider pr : p.providers) {
            String proc = pr.info.processName != null ? pr.info.processName : ai.processName;
            if (proc.equals(processName) && enabled(ai.packageName, pr.info, flags)) {
                ProviderInfo pi = provider(pr, flags, ai);
                if (pi != null) {
                    out.add(pi);
                }
            }
        }
        // Without the sort an app's own provider that uses Firebase ran
        // before FirebaseInitProvider (initOrder 100): "Default FirebaseApp
        // is not initialized in this process" (issues 129, 139).
        ProviderOrder.sort(out, pi -> pi.initOrder);
        return out;
    }

    /**
     * The providers with an authority of every installed package, or of the
     * process {@code processName} of {@code uid} when it is not null, those
     * with {@code metaDataKey} in their metadata when that is not null;
     * highest {@code initOrder} first (PackageManager.queryContentProviders).
     */
    List<ProviderInfo> contentProviders(String processName, int uid, int flags,
            String metaDataKey) {
        List<ProviderInfo> out = new ArrayList<>();
        for (String name : mControl.packageNames()) {
            PackageParser.Package p = get(name);
            if (p == null || p.providers.isEmpty()) {
                continue;
            }
            ApplicationInfo ai = applicationInfo(name, flags);
            if (ai == null || processName != null && ai.uid != uid) {
                continue;
            }
            for (PackageParser.Provider pr : p.providers) {
                String proc = pr.info.processName != null ? pr.info.processName : ai.processName;
                if (pr.info.authority == null || !enabled(name, pr.info, flags)
                        || processName != null && !processName.equals(proc)
                        || metaDataKey != null && (pr.metaData == null
                                || !pr.metaData.containsKey(metaDataKey))) {
                    continue;
                }
                ProviderInfo pi = provider(pr, flags, ai);
                if (pi != null) {
                    out.add(pi);
                }
            }
        }
        ProviderOrder.sort(out, pi -> pi.initOrder);
        return out;
    }

    private ProviderInfo provider(PackageParser.Provider pr, int flags, ApplicationInfo ai) {
        ProviderInfo pi = PackageParser.generateProviderInfo(pr, flags,
                FrameworkPackageUserState.DEFAULT, USER);
        if (pi == null) {
            return null;
        }
        pi = new ProviderInfo(pi);
        pi.applicationInfo = ai;
        if (pi.processName == null) {
            pi.processName = ai.processName;
        }
        return pi;
    }

    /** The component kinds {@link #query} finds by their intent filters. */
    private enum Kind {
        ACTIVITY, SERVICE, RECEIVER
    }

    /** The broadcast receivers whose intent filters match (queryIntentReceivers). */
    public List<android.content.pm.ResolveInfo> queryReceivers(Intent intent,
            String resolvedType, int flags) {
        return query(intent, resolvedType, flags, Kind.RECEIVER, false);
    }

    /** {@code name}'s answer of {@code kind}; nothing in it when there is none. */
    private android.content.pm.ResolveInfo resolved(ComponentName name, int flags, Kind kind) {
        android.content.pm.ResolveInfo ri = new android.content.pm.ResolveInfo();
        switch (kind) {
            case SERVICE -> ri.serviceInfo = serviceInfo(name, flags);
            case RECEIVER -> ri.activityInfo = receiverInfo(name, flags);
            case ACTIVITY -> ri.activityInfo = target(activityInfo(name, flags));
        }
        return ri.serviceInfo == null && ri.activityInfo == null ? null : ri;
    }

    /**
     * The services (or activities) whose intent filters match
     * {@code intent}, among {@code intent}'s package or every package sysd
     * announced, as PackageManager's queryIntentServices and
     * queryIntentActivities answer; an explicit component is that
     * component alone. {@code defaultOnly} adds CATEGORY_DEFAULT to the
     * categories, as MATCH_DEFAULT_ONLY does. Sorted by filter priority.
     */
    public List<android.content.pm.ResolveInfo> query(Intent intent, String resolvedType,
            int flags, boolean services, boolean defaultOnly) {
        return query(intent, resolvedType, flags, services ? Kind.SERVICE : Kind.ACTIVITY,
                defaultOnly);
    }

    private List<android.content.pm.ResolveInfo> query(Intent intent, String resolvedType,
            int flags, Kind kind, boolean defaultOnly) {
        List<android.content.pm.ResolveInfo> out = new ArrayList<>();
        ComponentName cn = intent.getComponent();
        if (cn != null) {
            android.content.pm.ResolveInfo ri = resolved(cn, flags, kind);
            if (ri != null) {
                out.add(ri);
            }
            return out;
        }
        java.util.Set<String> categories = new java.util.HashSet<>();
        if (intent.getCategories() != null) {
            categories.addAll(intent.getCategories());
        }
        if (defaultOnly) {
            categories.add(Intent.CATEGORY_DEFAULT);
        }
        String type = resolvedType != null ? resolvedType : intent.getType();
        List<String> pkgs = intent.getPackage() != null
                ? List.of(intent.getPackage()) : mControl.packageNames();
        for (String pkg : pkgs) {
            PackageParser.Package p = get(pkg);
            if (p == null) {
                continue;
            }
            List<? extends PackageParser.Component<? extends PackageParser.IntentInfo>> comps =
                    switch (kind) {
                        case SERVICE -> p.services;
                        case RECEIVER -> p.receivers;
                        case ACTIVITY -> p.activities;
                    };
            for (PackageParser.Component<? extends PackageParser.IntentInfo> c : comps) {
                for (PackageParser.IntentInfo f : c.intents) {
                    int match = f.match(intent.getAction(), type, intent.getScheme(),
                            intent.getData(), categories, TAG);
                    if (match < 0) {
                        continue;
                    }
                    ComponentName name = new ComponentName(pkg, c.className);
                    android.content.pm.ResolveInfo ri = resolved(name, flags, kind);
                    if (ri == null) {
                        break;
                    }
                    ri.priority = f.getPriority();
                    ri.match = match;
                    ri.isDefault = f.hasCategory(Intent.CATEGORY_DEFAULT);
                    if ((flags & android.content.pm.PackageManager.GET_RESOLVED_FILTER) != 0) {
                        ri.filter = f;
                    }
                    out.add(ri);
                    break;
                }
            }
        }
        out.sort((a, b) -> Integer.compare(b.priority, a.priority));
        return out;
    }

    /**
     * The content providers whose intent filters match {@code intent}
     * (queryIntentContentProviders), among its package or every package
     * sysd announced; an explicit component is that provider alone.
     * Sorted by filter priority.
     */
    public List<android.content.pm.ResolveInfo> queryProviders(Intent intent,
            String resolvedType, int flags) {
        List<android.content.pm.ResolveInfo> out = new ArrayList<>();
        ComponentName cn = intent.getComponent();
        if (cn != null) {
            ProviderInfo pi = providerInfo(cn, flags);
            if (pi != null) {
                android.content.pm.ResolveInfo ri = new android.content.pm.ResolveInfo();
                ri.providerInfo = pi;
                out.add(ri);
            }
            return out;
        }
        java.util.Set<String> categories = new java.util.HashSet<>();
        if (intent.getCategories() != null) {
            categories.addAll(intent.getCategories());
        }
        String type = resolvedType != null ? resolvedType : intent.getType();
        List<String> pkgs = intent.getPackage() != null
                ? List.of(intent.getPackage()) : mControl.packageNames();
        for (String pkg : pkgs) {
            PackageParser.Package p = get(pkg);
            if (p == null) {
                continue;
            }
            for (PackageParser.Provider pr : p.providers) {
                for (PackageParser.ProviderIntentInfo f : pr.intents) {
                    int match = f.match(intent.getAction(), type, intent.getScheme(),
                            intent.getData(), categories, TAG);
                    if (match < 0) {
                        continue;
                    }
                    ProviderInfo pi = providerInfo(new ComponentName(pkg, pr.className), flags);
                    if (pi == null) {
                        break;
                    }
                    android.content.pm.ResolveInfo ri = new android.content.pm.ResolveInfo();
                    ri.providerInfo = pi;
                    ri.priority = f.getPriority();
                    ri.match = match;
                    ri.isDefault = f.hasCategory(Intent.CATEGORY_DEFAULT);
                    if ((flags & PackageManager.GET_RESOLVED_FILTER) != 0) {
                        ri.filter = f;
                    }
                    out.add(ri);
                    break;
                }
            }
        }
        out.sort((a, b) -> Integer.compare(b.priority, a.priority));
        return out;
    }
}
