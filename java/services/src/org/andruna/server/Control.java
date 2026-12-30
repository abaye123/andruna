package org.andruna.server;

import android.util.Slog;

import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * sysd's control channel: the system server's standard input, one command
 * per line (ADR 0051, crates/andruna-sysd/src/framework.rs). Replies go to
 * standard output through {@link #reply}.
 *
 * <pre>
 * andruna-system 5
 * display &lt;width&gt; &lt;height&gt; &lt;dpi&gt; &lt;refresh Hz&gt;
 * package &lt;name&gt; &lt;uid&gt; &lt;permission,...|-&gt; [&lt;rationale,...|-&gt; [&lt;app op,...&gt;]]
 * launch &lt;seq&gt; &lt;package&gt; &lt;process&gt; &lt;uid&gt; &lt;activity|-&gt; [background]
 * broker &lt;handle&gt;   the broker channel (ADR 0073, ADR 0089)
 * window ... / window-closed ... / input-channel ...   ({@link TaskWindows})
 * task-display &lt;run&gt; &lt;width&gt; &lt;height&gt; &lt;dpi&gt; &lt;refresh Hz&gt;
 * task-config &lt;run&gt; &lt;changes&gt; &lt;configuration...&gt; | none
 * window-state &lt;run&gt; &lt;task&gt; focused|visible|minimized
 * window-input &lt;run&gt;   the background driver gives the window input
 * close-request &lt;run&gt; keep|end
 * start-activity &lt;package&gt; &lt;activity|-&gt; user &lt;asked&gt;
 * notification-click &lt;package&gt; &lt;id&gt; &lt;tag in hex|-&gt;
 * notification-action &lt;package&gt; &lt;id&gt; &lt;tag in hex|-&gt; &lt;index&gt; &lt;key&gt; locked|unlocked &lt;text in hex|-&gt;
 * packages-known   every installed package was told (at the start)
 * shortcut-open &lt;package&gt; &lt;id in hex&gt;
 * package-reset &lt;package&gt; cleared|removed
 * process-exit &lt;run&gt; &lt;seq&gt; &lt;code&gt; &lt;cause&gt; &lt;text...|-&gt;
 * start-failed &lt;package&gt; &lt;process&gt; &lt;asked&gt; &lt;reason...&gt;
 * package-stopped &lt;package|-&gt; &lt;number&gt; &lt;cause|-&gt;
 * process-limits &lt;cached&gt; &lt;cached per app&gt; &lt;cached memory&gt;
 * process-windows own|main (whether activities of another process than the
 *     main one run in it, in a window of its own, ADR 0262)
 * process-memory &lt;run&gt; &lt;bytes&gt;
 * window-opened &lt;run&gt; &lt;activity|-&gt;
 * package-changed &lt;package&gt;
 * </pre>
 *
 * <p>{@code <run>} is {@code <package> <process> <pid>} ({@link ProcessRun},
 * ADR 0262): the process by its name in the manifest, and its id, so that
 * what is said late of a process is not taken for the next one. Replies
 * about a process name it alike.
 *
 * <p>{@code start-activity}: the user started a package that runs, whose
 * window sysd brought forward; {@code asked} is the last stop before it
 * ({@link PackageStops}). {@code notification-click}: the user clicked
 * a notification; its content intent says what starts.
 * {@code notification-action}: the user pressed one of its buttons, with
 * the text typed for it (ADR 0207). The system server
 * asks for windows with {@code focus <run> <task>} (bring it forward)
 * and {@code start <package> <process> <activity>} (start the process, for
 * activities that wait for it).
 *
 * <p>{@code process-exit}: an app process ended. {@code seq} is its
 * {@code launch}'s; the code, the causes and the text are those of sysd's
 * {@code exits} module, which {@link ExitRecords} turns into Android's exit
 * reasons, and {@link AppServices} into what becomes of its services.
 *
 * <p>{@code start-failed}: sysd refused a {@code start-process} or a
 * {@code start}, so nobody needs to wait for the process.
 *
 * <p>{@code window-opened}: a start of the package found its process
 * running without a window, and sysd gave it one (the {@code window} line
 * came before): the activity, or the launcher activity, is launched there.
 *
 * <p>{@code package-reset}: sysd cleared the package's data or uninstalled
 * it (it stopped the app first). What the services hold for the package
 * goes, as Android's clearApplicationUserData and package removal drop it:
 * notifications and channels, alarms, jobs, dynamic shortcuts, pending
 * intents and runtime receivers ({@link PackageListener}); a removed
 * package is forgotten here too. Answered with {@code package-reset
 * <package> <what>=<count>...}, and with {@code package-kept <package>}
 * once the files of the services are without it (ADR 0204).
 *
 * <p>{@code package-changed}: sysd installed or updated the package; what
 * was read from its APKs before is read again ({@link Packages#forget}).
 *
 * <p>{@code window-state}: how Windows shows the package's task window, sent
 * when it opens and on every change; {@code close-request}: the user closed
 * it; {@code end}: an app whose last window this is ends, instead of being
 * kept for a while (ADR 0291). The task is 1, the one window a package has. Both go to
 * {@link Lifecycle}; the second is answered with {@code task-empty} when the
 * activities are destroyed.
 *
 * <p>{@code dpi} is a monitor's effective DPI (96 at 100%); the display's
 * density follows ADR 0031 ({@link DisplaySpec#densityDpi}). The task lines
 * describe the monitor and the configuration of a package's task window
 * (ADR 0088, {@link TaskConfig}).
 */
public final class Control {
    private static final String TAG = "AndrunaControl";
    public static final int VERSION = 5;
    public static final String REPLY_PREFIX = "@andruna ";

    /** The networks apps have (sysd's {@code network} line); null before it. */
    private List<NetworkState> mNetworks;
    /** The PC's other networks (sysd's {@code network-others} line). */
    private volatile List<NetworkState> mOtherNetworks = java.util.Collections.emptyList();
    private final List<java.util.function.Consumer<List<NetworkState>>> mNetworkListeners =
            new ArrayList<>();

    /** The user's languages sysd sent last (its {@code locales} line), or null. */
    private String mLocales;
    private java.util.function.Consumer<String> mLocalesListener;
    private String mClock;
    private java.util.function.Consumer<String> mClockListener;

    private boolean mAutoTime;
    private boolean mAutoTimeZone;
    private Runnable mAutoTimeListener;

    /** Whether Windows sets its clock by itself. */
    synchronized boolean autoTime() {
        return mAutoTime;
    }

    /** Whether Windows sets its time zone by itself. */
    synchronized boolean autoTimeZone() {
        return mAutoTimeZone;
    }

    /** Runs {@code l} when one of the two changes, as {@link #setLocalesListener}. */
    synchronized void setAutoTimeListener(Runnable l) {
        mAutoTimeListener = l;
    }

    /** Gets the hours of Windows' clock, "12", "24" or "-", as {@link #setLocalesListener}. */
    synchronized void setClockListener(java.util.function.Consumer<String> l) {
        mClockListener = l;
        if (mClock != null) {
            l.accept(mClock);
        }
    }

    /**
     * Gives {@code l} the user's languages (a list of language tags) sysd
     * sends from now on, and the last ones sent. Called with the lock
     * held: it only posts.
     */
    synchronized void setLocalesListener(java.util.function.Consumer<String> l) {
        mLocalesListener = l;
        if (mLocales != null) {
            l.accept(mLocales);
        }
    }

    /**
     * Windows' proxy settings in Android's terms (sysd's {@code proxy}
     * line, ADR 0148): a proxy for HTTP and HTTPS with its exclusion list,
     * or a PAC address, or neither.
     */
    public static final class ProxySpec {
        /** The proxy's host, or null. */
        public final String host;
        public final int port;
        /** Android exclusion list entries. */
        public final String[] exclusions;
        /** The PAC address, or null. */
        public final String pac;

        ProxySpec(String host, int port, String[] exclusions, String pac) {
            this.host = host;
            this.port = port;
            this.exclusions = exclusions;
            this.pac = pac;
        }

        boolean same(ProxySpec o) {
            return o != null && java.util.Objects.equals(host, o.host) && port == o.port
                    && Arrays.equals(exclusions, o.exclusions)
                    && java.util.Objects.equals(pac, o.pac);
        }
    }

    private ProxySpec mProxy;
    private static volatile Runnable sProxyListener;

    /** The proxy sysd reported, or null before its line. */
    public synchronized ProxySpec proxy() {
        return mProxy;
    }

    /** Called (on a thread of its own) when the proxy changes. */
    static void setProxyListener(Runnable r) {
        sProxyListener = r;
    }

    /**
     * The networks sysd reported, the default one first; none before its
     * line.
     */
    public synchronized List<NetworkState> networks() {
        return mNetworks != null ? mNetworks : java.util.Collections.emptyList();
    }

    /**
     * Gives {@code l} the networks now (when sysd reported them) and each
     * later list, in order. It is called with the lock held, so it only
     * posts to a thread of its own.
     */
    public synchronized void addNetworkListener(
            java.util.function.Consumer<List<NetworkState>> l) {
        mNetworkListeners.add(l);
        if (mNetworks != null) {
            l.accept(mNetworks);
        }
    }

    private volatile java.util.function.BiConsumer<Integer, NetworkState> mJoinedListener;

    /**
     * Gets the network joined for one app (sysd's {@code network-app} line,
     * ADR 0267): the join's number and the network, null for none. It only
     * posts.
     */
    void setJoinedListener(java.util.function.BiConsumer<Integer, NetworkState> l) {
        mJoinedListener = l;
    }

    private volatile Runnable mWifiListener;

    /** Told when the {@code wifi} line changed ({@link #wifi}). It only posts. */
    void setWifiListener(Runnable l) {
        mWifiListener = l;
    }

    /** The PC's power state (sysd's {@code power} line, ADR 0123). */
    public static final class PowerSpec {
        /** On AC power; false on battery or unknown. */
        public final boolean ac;
        /** Battery level in percent, -1 without a battery or unknown. */
        public final int batteryPercent;
        /** Windows' battery saver is on. */
        public final boolean saver;

        public PowerSpec(boolean ac, int batteryPercent, boolean saver) {
            this.ac = ac;
            this.batteryPercent = batteryPercent;
            this.saver = saver;
        }
    }

    private PowerSpec mPower;

    /** The PC's Wi-Fi adapter (sysd's {@code wifi} line, ADR 0124). */
    public static final class WifiSpec {
        /** {@code absent}, {@code disconnected} or {@code connected}. */
        public final String link;
        /** The connected adapter's IPv4 address, or null. */
        public final String ipv4;

        public WifiSpec(String link, String ipv4) {
            this.link = link;
            this.ipv4 = ipv4;
        }
    }

    private WifiSpec mWifi;

    private boolean mWifiWaited;

    /**
     * The Wi-Fi adapter sysd reported. The first call waits for its line
     * (sysd sends it at the start, before the networks, and again when the
     * adapter changes, comes or goes); null
     * without one.
     */
    public synchronized WifiSpec wifi() {
        if (!mWifiWaited) {
            long end = System.currentTimeMillis() + 5_000;
            while (mWifi == null && System.currentTimeMillis() < end) {
                try {
                    wait(200);
                } catch (InterruptedException e) {
                    break;
                }
            }
            mWifiWaited = true;
        }
        return mWifi;
    }

    /** The power state sysd reported, or null before its line. */
    public synchronized PowerSpec power() {
        return mPower;
    }
    /** A launch sysd announced before it started the app's process. */
    public static final class Launch {
        public final long seq;
        public final String packageName;
        /** The process sysd starts for it. */
        public final ProcessKey key;
        public final int uid;
        /** The activity, or null for the launcher activity. */
        public final String activity;
        /**
         * A process the system server asked for ({@code start-process}):
         * no window and no activity, for a broadcast, a service or a job.
         */
        public final boolean background;
        /** The last stop when sysd began this start ({@link PackageStops#now}). */
        final long stops;

        Launch(long seq, ProcessKey key, int uid, String activity, boolean background,
                long stops) {
            this.stops = stops;
            this.seq = seq;
            this.packageName = key.packageName;
            this.key = key;
            this.uid = uid;
            this.activity = activity;
            this.background = background;
        }
    }

    /** A package sysd announced, with the permissions it granted. */
    public static final class Pkg {
        public final String name;
        public final int uid;
        public final List<String> granted;
        /** Runtime permissions denied once: show a rationale (ADR 0134). */
        public final List<String> rationale;
        /**
         * The app ops of special app accesses the user allowed
         * ({@code AppOpsManager.OPSTR_*}, all files access, ADR 0146):
         * {@code MODE_ALLOWED}.
         */
        public final List<String> ops;

        Pkg(String name, int uid, List<String> granted) {
            this(name, uid, granted, new ArrayList<>(), new ArrayList<>());
        }

        Pkg(String name, int uid, List<String> granted, List<String> rationale,
                List<String> ops) {
            this.name = name;
            this.uid = uid;
            this.granted = granted;
            this.rationale = rationale;
            this.ops = ops;
        }
    }

    /** The PC's Bluetooth radio: {@code absent}, {@code off} or {@code on}. */
    public static final class BluetoothSpec {
        public final String state;
        public final boolean lowEnergy;
        public final boolean classic;

        public BluetoothSpec(String state, boolean lowEnergy, boolean classic) {
            this.state = state;
            this.lowEnergy = lowEnergy;
            this.classic = classic;
        }

        public boolean present() {
            return !state.equals("absent");
        }
    }

    /** A monitor, as sysd measured it. */
    public static final class DisplaySpec {
        public final int width;
        public final int height;
        /** Effective DPI (96 at 100%). */
        public final int dpi;
        public final float refreshRate;

        public DisplaySpec(int width, int height, int dpi, float refreshRate) {
            this.width = width;
            this.height = height;
            this.dpi = dpi;
            this.refreshRate = refreshRate;
        }

        /**
         * Android's densityDpi for the monitor: one dp is one Windows
         * effective pixel, {@code dpi * 160 / 96} rounded (ADR 0031).
         */
        public int densityDpi() {
            return (dpi * android.util.DisplayMetrics.DENSITY_DEFAULT + 48) / 96;
        }

        public boolean sameAs(DisplaySpec o) {
            return o != null && o.width == width && o.height == height && o.dpi == dpi
                    && Float.compare(o.refreshRate, refreshRate) == 0;
        }

        @Override
        public String toString() {
            return width + "x" + height + " " + dpi + " dpi " + refreshRate + " Hz";
        }
    }

    /** Hears about task windows (the activity and display services). */
    public interface TaskListener {
        /** The task window of {@code run} is on {@code display} now. */
        void onTaskDisplay(ProcessRun run, DisplaySpec display);

        /** The task window of {@code run} has configuration {@code config}. */
        void onTaskConfig(ProcessRun run, TaskConfig config);

        /** sysd answered that {@code run} has no task window. */
        default void onNoTaskWindow(ProcessRun run) {}

        /** Windows shows the task window of {@code run} as {@code state}. */
        default void onWindowState(ProcessRun run, Lifecycle.Window state) {}

        /** The background driver gives the task window of {@code run} input. */
        default void onWindowInput(ProcessRun run) {}

        /** The user closed the task window of {@code run}. */
        default void onCloseRequest(ProcessRun run, boolean ends) {}

        /**
         * The user started a running package, after the stop {@code asked}
         * ({@link PackageStops}); {@code activity} may be null.
         */
        default void onStartActivity(String packageName, String activity, long asked) {}
    }

    private static final String POST_NOTIFICATIONS =
            android.Manifest.permission.POST_NOTIFICATIONS;

    /** Drops what a service holds for a package (its data was cleared, or it was removed). */
    public interface PackageListener {
        /**
         * Forgets {@code packageName}'s state; the number of items dropped
         * per kind, for the reply (for example "alarms" to 2).
         */
        Map<String, Integer> forgetPackage(String packageName);
    }

    private final List<PackageListener> mPackageListeners = new ArrayList<>();
    /** Listeners told only when the package was removed (not when its data was cleared). */
    private final List<PackageListener> mRemovalListeners = new ArrayList<>();

    public void addPackageListener(PackageListener l) {
        synchronized (mPackageListeners) {
            mPackageListeners.add(l);
        }
    }

    /**
     * {@code l} forgets a package only when it is uninstalled: what Android
     * keeps across clearing an app's data (its component enabled states).
     */
    public void addRemovalListener(PackageListener l) {
        synchronized (mPackageListeners) {
            mRemovalListeners.add(l);
        }
    }

    private volatile java.util.function.Consumer<String> mNotificationsOff = pkg -> {};

    /**
     * {@code l} hears of a package that may no longer show notifications,
     * with this object's lock held: it only hands that on.
     */
    void setNotificationsOffListener(java.util.function.Consumer<String> l) {
        mNotificationsOff = l;
    }

    private volatile java.util.function.Consumer<String> mPackageFiles = pkg -> {};

    /** {@code forget} drops what was read from a package's APKs. */
    public void setPackageFilesListener(java.util.function.Consumer<String> forget) {
        mPackageFiles = forget;
    }

    private boolean mServicesCreated;
    /** Resets from before the start, until the services are created; whether removed. */
    private final Map<String, Boolean> mEarlyResets = new java.util.LinkedHashMap<>();
    private boolean mPackagesKnown;

    /** Every service is created: they hear of the resets that came before. */
    void servicesCreated() {
        Map<String, Boolean> early;
        synchronized (this) {
            mServicesCreated = true;
            early = new java.util.LinkedHashMap<>(mEarlyResets);
            mEarlyResets.clear();
        }
        early.forEach((pkg, removed) -> {
            // Not the package itself: it may be installed again.
            replyReset(pkg, forget(pkg, removed));
        });
    }

    /** Waits until sysd told of every installed package; it does so at the start. */
    synchronized void awaitPackages() {
        long end = System.currentTimeMillis() + PACKAGES_MS;
        while (!mPackagesKnown && System.currentTimeMillis() < end) {
            try {
                wait(500);
            } catch (InterruptedException e) {
                break;
            }
        }
        if (!mPackagesKnown) {
            Slog.e(TAG, "sysd did not tell of all packages");
        }
    }

    private static final long PACKAGES_MS = 60_000;

    private static void replyReset(String packageName, Map<String, Integer> dropped) {
        // sysd counts for the package again once it has the answer.
        Missing.forget(packageName);
        StringBuilder line = new StringBuilder("package-reset ").append(packageName);
        dropped.forEach((k, v) -> line.append(' ').append(k).append('=').append(v));
        reply(line.toString());
        // Until sysd has this, it asks again at the next start.
        StateWriter.SYSTEM.whenKept(() -> reply("package-kept " + packageName));
    }

    /** Applies {@code package-reset}: the services forget the package. */
    private void resetPackage(String packageName, boolean removed) {
        boolean early;
        synchronized (this) {
            early = !mServicesCreated;
            if (early) {
                mEarlyResets.merge(packageName, removed, Boolean::logicalOr);
            }
        }
        Map<String, Integer> installer = removed ? forgetInstaller(packageName) : Map.of();
        if (early) {
            // servicesCreated() tells the services.
            return;
        }
        Map<String, Integer> dropped = forget(packageName, removed);
        dropped.putAll(installer);
        if (removed) {
            mSiteLinks.remove(packageName);
            synchronized (this) {
                mPackages.remove(packageName);
            }
            mLaunches.dropIf(l -> l.packageName.equals(packageName));
            mPackageFiles.accept(packageName);
        }
        replyReset(packageName, dropped);
    }

    /** The services forget the package; how many items of each kind. */
    private Map<String, Integer> forget(String packageName, boolean removed) {
        List<PackageListener> ls;
        synchronized (mPackageListeners) {
            ls = new ArrayList<>(mPackageListeners);
            if (removed) {
                ls.addAll(mRemovalListeners);
            }
        }
        Map<String, Integer> dropped = new java.util.TreeMap<>();
        for (PackageListener l : ls) {
            try {
                l.forgetPackage(packageName).forEach((k, v) -> dropped.merge(k, v, Integer::sum));
            } catch (RuntimeException e) {
                Slog.w(TAG, "a service did not forget " + packageName, e);
            }
        }
        return dropped;
    }

    /** How long an attaching process waits for the line of its launch. */
    private static final long LAUNCH_LINE_MS = 15_000;
    private final Launches<Launch> mLaunches = new Launches<>();

    private volatile ExitRecords mExits;

    /** Hears about processes that ended or did not start (the activity manager). */
    interface ProcessListener {
        /** {@code waiting} is the launch of a process that ended before it attached, else null. */
        void onProcessExit(ProcessRun run, String cause, Launch waiting);

        /** {@code asked}: the last stop when it was asked for ({@link PackageStops}). */
        void onStartFailed(ProcessKey key, long asked, String reason);

        /** sysd stops {@code packageName} for {@code cause}, the stop {@code number}. */
        void onPackageStopped(String packageName, long number, String cause);

        /** {@code activity} is null for the launcher activity. */
        void onWindowOpened(ProcessRun run, String activity);

        /** The further window {@code run}, which the system server asked for, does not come. */
        void onWindowRefused(ProcessRun run, String reason);

        /** The window {@code run} is gone. */
        void onWindowClosed(ProcessRun run);

        /** Whether tasks of {@code packageName} have windows of their own (ADR 0270). */
        void onTaskWindows(String packageName, boolean several);

        /** Windows is short of memory, or not any more. */
        void onLowMemory(boolean low);

        /** How many processes nobody needs are kept (ADR 0262). */
        void onProcessLimits(ProcessRanking.Limits limits);

        /** Whether each process shows its activities in a window of its own (ADR 0262). */
        void onOwnWindows(boolean own);

        /** The private memory of {@code run}, which became cached. */
        void onProcessMemory(ProcessRun run, long bytes);
    }

    /** The app processes that attached and did not end, by process id. */
    private final ProcessRuns mRuns = new ProcessRuns();

    ProcessRuns runs() {
        return mRuns;
    }

    private final PackageStops mStops = new PackageStops();

    /** The stops of packages, and what is from before them. */
    PackageStops stops() {
        return mStops;
    }

    private volatile ProcessListener mProcessListener;

    void setProcessListener(ProcessListener l) {
        mProcessListener = l;
    }

    private volatile java.util.function.IntConsumer mExitListener;

    /** Hears the id of every app process that ended, also of one that never attached. */
    void setExitListener(java.util.function.IntConsumer l) {
        mExitListener = l;
    }

    private final List<java.util.function.Consumer<ProcessRun>> mWindowClosedListeners =
            new java.util.concurrent.CopyOnWriteArrayList<>();

    /** {@code l} hears of every task window that is gone, with this object locked. */
    void addWindowClosedListener(java.util.function.Consumer<ProcessRun> l) {
        mWindowClosedListeners.add(l);
    }

    /** Where {@code process-exit} lines go; written out when the channel closes. */
    void setExitRecords(ExitRecords exits) {
        mExits = exits;
    }

    private boolean applyProcessExit(String line) {
        String[] w = line.split(" ", 8);
        if (w.length != 8) {
            return false;
        }
        ProcessRun run;
        long seq;
        int code;
        try {
            run = ProcessRun.parse(w, 1);
            seq = Long.parseLong(w[4]);
            code = Integer.parseInt(w[5]);
        } catch (NumberFormatException e) {
            return false;
        }
        // It may have ended before it attached.
        Launch waiting = mLaunches.drop(seq);
        Pkg p = pkg(w[1]);
        ExitRecords exits = mExits;
        if (p != null && exits != null) {
            exits.exited(run, seq, code, w[6], w[7].equals("-") ? null : w[7], p.uid);
        }
        ProcessListener l = mProcessListener;
        if (l != null) {
            l.onProcessExit(run, w[6], waiting);
        }
        mRuns.ended(run.pid, seq);
        java.util.function.IntConsumer ended = mExitListener;
        if (ended != null) {
            ended.accept(run.pid);
        }
        return true;
    }

    /**
     * The installer of record the user set (ADR 0174), and the curated
     * list; set by the system server before the control reader starts.
     */
    private volatile InstallerSources mInstallerSources = new InstallerSources(null);
    /** Held for changes of the installer sources, so that none goes to the replaced ones. */
    private final Object mInstallerLock = new Object();
    /** Package to the SHA-256 digests of its signing certificates (sysd's package-signers). */
    private final Map<String, List<String>> mSigners = new HashMap<>();

    void setInstallerSources(InstallerSources s) {
        synchronized (mInstallerLock) {
            // What came before the services were created: sysd's resets
            // first, then its list and the user's choices.
            synchronized (this) {
                mEarlyResets.forEach((pkg, removed) -> {
                    if (removed) {
                        s.forgetPackage(pkg);
                    }
                });
            }
            s.copyFrom(mInstallerSources);
            mInstallerSources = s;
        }
    }

    public InstallerSources installerSources() {
        return mInstallerSources;
    }

    /** The signing certificate digests sysd gave for {@code packageName}, possibly empty. */
    public synchronized List<String> signers(String packageName) {
        List<String> s = mSigners.get(packageName);
        return s != null ? s : java.util.Collections.emptyList();
    }

    /** The app that installed {@code packageName} (ADR 0211), or null. */
    public synchronized String installerOf(String packageName) {
        return mInstallers.get(packageName);
    }

    /** The installers of record sysd gave, by package. */
    private final Map<String, String> mInstallers = new HashMap<>();
    /** How many package-installer lines were applied, and the last one's number per package. */
    private long mInstallerLines;
    private final Map<String, Long> mInstallerLineOf = new HashMap<>();

    /** The number of package-installer lines applied so far. */
    public synchronized long installerLines() {
        return mInstallerLines;
    }

    /**
     * Waits until a package-installer line for {@code packageName} after the
     * first {@code after} lines was applied: sysd sends it last when it
     * announces an installed package, so the package's other lines are in
     * effect. False after {@code timeoutMs}.
     */
    public synchronized boolean awaitInstallerLine(String packageName, long after,
            long timeoutMs) {
        long end = System.currentTimeMillis() + timeoutMs;
        while (mInstallerLineOf.getOrDefault(packageName, 0L) <= after) {
            long left = end - System.currentTimeMillis();
            if (left <= 0) {
                return false;
            }
            try {
                wait(left);
            } catch (InterruptedException e) {
                return false;
            }
        }
        return true;
    }

    /** Whether {@code packageName} is reported as installed from Google Play now. */
    public boolean installedFromPlay(String packageName) {
        return mInstallerSources.applies(packageName, signers(packageName));
    }

    /**
     * The installer lines (ADR 0174):
     * <pre>
     * installer-list &lt;installer-allowlist.json in hex|-&gt;
     * package-signers &lt;package&gt; &lt;sha256,...|-&gt;
     * installer-source &lt;package&gt; on|off|default
     * </pre>
     * {@code installer-source} is answered with {@code installer-source
     * <package> <on|off|default> <applied|not-applied>}: the user's choice
     * and whether the app is reported as installed from Google Play now.
     */
    private boolean applyInstaller(String[] w) {
        if (w[0].equals("installer-list")) {
            if (w.length != 2) {
                return false;
            }
            if (w[1].equals("-")) {
                return true;
            }
            String json;
            try {
                if (w[1].length() % 2 != 0) {
                    return false;
                }
                byte[] b = new byte[w[1].length() / 2];
                for (int i = 0; i < b.length; i++) {
                    b[i] = (byte) Integer.parseInt(w[1].substring(2 * i, 2 * i + 2), 16);
                }
                json = new String(b, StandardCharsets.UTF_8);
            } catch (NumberFormatException e) {
                return false;
            }
            int n;
            synchronized (mInstallerLock) {
                n = InstallerAllowlist.parse(json, mInstallerSources);
            }
            Slog.i(TAG, "installer list: " + n + " entries");
            return n >= 0;
        }
        if (w[0].equals("package-installer")) {
            // package-installer <package> <installer|-> (ADR 0211).
            if (w.length != 3 || !InstallerSources.validPackage(w[1])
                    || (!w[2].equals("-") && !InstallerSources.validPackage(w[2]))) {
                return false;
            }
            synchronized (this) {
                if (w[2].equals("-")) {
                    mInstallers.remove(w[1]);
                } else {
                    mInstallers.put(w[1], w[2]);
                }
                mInstallerLines++;
                mInstallerLineOf.put(w[1], mInstallerLines);
                notifyAll();
            }
            return true;
        }
        if (w[0].equals("package-signers")) {
            if (w.length != 3 || !InstallerSources.validPackage(w[1])) {
                return false;
            }
            List<String> digests = new ArrayList<>();
            if (!w[2].equals("-")) {
                for (String d : w[2].split(",")) {
                    String ok = InstallerSources.digest(d);
                    if (ok == null) {
                        return false;
                    }
                    digests.add(ok);
                }
            }
            synchronized (this) {
                mSigners.put(w[1], digests);
            }
            return true;
        }
        if (w.length != 3 || !InstallerSources.validPackage(w[1])) {
            return false;
        }
        int choice;
        switch (w[2]) {
            case "on": choice = InstallerSources.ON; break;
            case "off": choice = InstallerSources.OFF; break;
            case "default": choice = InstallerSources.FOLLOW_LIST; break;
            default: return false;
        }
        synchronized (mInstallerLock) {
            mInstallerSources.set(w[1], choice);
        }
        reply("installer-source " + w[1] + " " + w[2] + " "
                + (installedFromPlay(w[1]) ? "applied" : "not-applied"));
        return true;
    }

    private volatile Links mLinks;

    /** Who opens the links of {@code open-link} lines (ADR 0199). */
    void setLinks(Links links) {
        mLinks = links;
    }

    /** Forgets the installer choice and signers of an uninstalled package. */
    private Map<String, Integer> forgetInstaller(String packageName) {
        boolean had;
        synchronized (mInstallerLock) {
            had = mInstallerSources.forgetPackage(packageName);
        }
        synchronized (this) {
            mSigners.remove(packageName);
            mInstallers.remove(packageName);
        }
        return java.util.Map.of("installer-source", had ? 1 : 0);
    }
    private final Map<String, Pkg> mPackages = new HashMap<>();
    private BluetoothSpec mBluetooth;
    private List<String> mFeatures = new ArrayList<>();
    private boolean mFeaturesKnown;
    private DisplaySpec mDisplay;
    private boolean mHello;
    // By window, whichever run of its process it is of (ProcessRun.anyRun).
    private final Map<ProcessRun, DisplaySpec> mTaskDisplays = new HashMap<>();
    private final Map<ProcessRun, TaskConfig> mTaskConfigs = new HashMap<>();
    /** Task configuration lines received per window ("none" included). */
    private final Map<ProcessRun, Integer> mTaskConfigCount = new HashMap<>();
    /** How Windows shows the task windows. */
    private final Map<ProcessRun, Shown> mWindowStates = new HashMap<>();

    /** How Windows shows the task window of the process {@code pid}, 0 before it has one. */
    private static final class Shown {
        final int pid;
        final Lifecycle.Window state;

        Shown(int pid, Lifecycle.Window state) {
            this.pid = pid;
            this.state = state;
        }
    }

    private final List<TaskListener> mListeners = new ArrayList<>();

    /**
     * Standard output itself: RuntimeInit.main redirects System.out and
     * System.err to the log for an application process, so replies are
     * written to file descriptor 1 directly.
     */
    private static final PrintStream OUT = new PrintStream(
            new FileOutputStream(FileDescriptor.out), true, StandardCharsets.UTF_8);

    /** Writes a reply line for sysd. */
    private static volatile java.util.function.BiConsumer<String, Integer> sMediaButtons;

    /** Where {@code media-button} lines go (the media session service). */
    static void setMediaButtonHandler(java.util.function.BiConsumer<String, Integer> h) {
        sMediaButtons = h;
    }

    public static void reply(String line) {
        synchronized (OUT) {
            OUT.print(REPLY_PREFIX + line + '\n');
            OUT.flush();
        }
    }

    public void addTaskListener(TaskListener l) {
        synchronized (mListeners) {
            mListeners.add(l);
        }
    }

    private List<TaskListener> listeners() {
        synchronized (mListeners) {
            return new ArrayList<>(mListeners);
        }
    }

    /** What sysd found about the packages' web links (ADR 0249). */
    private final Map<String, DomainRules.Links> mSiteLinks =
            new java.util.concurrent.ConcurrentHashMap<>();

    /** What the user chose for an app's network (ADR 0250). */
    public static final class AppNetwork {
        /** Of {@link #network}: the PC's networks. */
        public static final int AUTO = 0;
        /** Of {@link #network}: the chosen adapter is not connected. */
        public static final int NONE = -1;

        /** The id of the app's only network, or one of the above. */
        public final int network;
        /** Whether it has Windows' proxy; else {@link #proxy}. */
        public final boolean windowsProxy;
        /** Its own proxy; null for none. */
        public final ProxySpec proxy;

        AppNetwork(int network, boolean windowsProxy, ProxySpec proxy) {
            this.network = network;
            this.windowsProxy = windowsProxy;
            this.proxy = proxy;
        }

        boolean sameProxy(AppNetwork o) {
            return windowsProxy == o.windowsProxy
                    && (proxy == null ? o.proxy == null : proxy.same(o.proxy));
        }

        /**
         * {@code package-network <name> <network id|auto|none>
         * <windows|none|own> <host|-> <port>}; null for another line.
         */
        static AppNetwork parse(String[] w) {
            if (w.length != 6) {
                return null;
            }
            try {
                int network = w[2].equals("auto") ? AUTO
                        : w[2].equals("none") ? NONE : Integer.parseInt(w[2]);
                switch (w[3]) {
                    case "windows":
                        return new AppNetwork(network, true, null);
                    case "none":
                        return new AppNetwork(network, false, null);
                    case "own":
                        // As Windows' bypass list for the PC itself.
                        return new AppNetwork(network, false, new ProxySpec(w[4],
                                Integer.parseInt(w[5]),
                                new String[] {"localhost", "127.*", "[::1]"}, null));
                    default:
                        return null;
                }
            } catch (NumberFormatException e) {
                return null;
            }
        }
    }

    private static final AppNetwork THE_PCS = new AppNetwork(AppNetwork.AUTO, true, null);
    private final Map<String, AppNetwork> mAppNetworks =
            new java.util.concurrent.ConcurrentHashMap<>();
    /** Gets a package whose network or proxy changed, and whether the proxy did. */
    private volatile java.util.function.BiConsumer<String, Boolean> mAppNetworkListener;

    void setAppNetworkListener(java.util.function.BiConsumer<String, Boolean> l) {
        mAppNetworkListener = l;
    }

    /** What the user chose for a package; the PC's network and proxy without a choice. */
    public AppNetwork appNetwork(String packageName) {
        AppNetwork n = packageName != null ? mAppNetworks.get(packageName) : null;
        return n != null ? n : THE_PCS;
    }

    /** The proxy of an app: its own, or Windows'; null for none. */
    public ProxySpec proxyOf(String packageName) {
        AppNetwork n = appNetwork(packageName);
        return n.windowsProxy ? proxy() : n.proxy;
    }

    /** The networks of a package among these (ADR 0250). */
    List<NetworkState> viewOf(String packageName, List<NetworkState> networks,
            List<NetworkState> others) {
        int id = appNetwork(packageName).network;
        return id == AppNetwork.AUTO ? networks : NetworkCallbacks.only(id, networks, others);
    }

    /** The networks a package has now. */
    List<NetworkState> networksFor(String packageName) {
        return viewOf(packageName, networks(), mOtherNetworks);
    }

    /** The packages that do not have Windows' proxy. */
    List<String> packagesWithOwnProxy() {
        List<String> out = new ArrayList<>();
        for (Map.Entry<String, AppNetwork> e : mAppNetworks.entrySet()) {
            if (!e.getValue().windowsProxy) {
                out.add(e.getKey());
            }
        }
        return out;
    }

    public List<NetworkState> otherNetworks() {
        return mOtherNetworks;
    }

    private boolean applyAppNetwork(String[] w) {
        AppNetwork n = AppNetwork.parse(w);
        if (n == null) {
            return false;
        }
        AppNetwork before = appNetwork(w[1]);
        mAppNetworks.put(w[1], n);
        java.util.function.BiConsumer<String, Boolean> l = mAppNetworkListener;
        if (l != null && (before.network != n.network || !before.sameProxy(n))) {
            l.accept(w[1], !before.sameProxy(n));
        }
        return true;
    }

    /** The verified web links of a package, or null: none. */
    DomainRules.Links links(String packageName) {
        return mSiteLinks.get(packageName);
    }

    /**
     * {@code package-links <package> <on|off> <installed, ms> <host,...|->}:
     * whether its links may open the app, and the hosts whose sites
     * confirmed it. Replaces what was said before.
     */
    private boolean applyLinks(String[] w) {
        if (w.length != 5 || !(w[2].equals("on") || w[2].equals("off"))) {
            return false;
        }
        long installed;
        try {
            installed = Long.parseLong(w[3]);
        } catch (NumberFormatException e) {
            return false;
        }
        mSiteLinks.put(w[1], new DomainRules.Links(w[2].equals("on"), installed,
                w[4].equals("-") ? List.of() : List.of(w[4].split(","))));
        return true;
    }

    /** Applies one control line; false for a line it does not accept. */
    public boolean apply(String line) {
        String[] w = line.trim().split(" ");
        if (w.length > 0 && (w[0].equals("installer-list") || w[0].equals("package-signers")
                || w[0].equals("installer-source") || w[0].equals("package-installer"))) {
            return applyInstaller(w);
        }
        if (w.length > 0 && w[0].equals("package-links")) {
            return applyLinks(w);
        }
        if (w.length > 0 && w[0].equals("package-network")) {
            return applyAppNetwork(w);
        }
        // Listeners run outside the lock (they call into the app).
        if (w.length > 0 && w[0].equals("task-display")) {
            DisplaySpec d;
            ProcessRun run;
            synchronized (this) {
                try {
                    if (w.length != 8) {
                        return false;
                    }
                    run = ProcessRun.parse(w, 1);
                    d = new DisplaySpec(Integer.parseInt(w[4]), Integer.parseInt(w[5]),
                            Integer.parseInt(w[6]), Float.parseFloat(w[7]));
                } catch (NumberFormatException e) {
                    return false;
                }
                mTaskDisplays.put(run.anyRun(), d);
            }
            for (TaskListener l : listeners()) {
                l.onTaskDisplay(run, d);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("package-reset")) {
            // Outside the lock: the services call back into it.
            if (w.length != 3 || !(w[2].equals("cleared") || w[2].equals("removed"))) {
                return false;
            }
            resetPackage(w[1], w[2].equals("removed"));
            return true;
        }
        if (w.length == 1 && w[0].equals("packages-known")) {
            synchronized (this) {
                mPackagesKnown = true;
                notifyAll();
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("package-changed")) {
            // Outside the lock too: Packages asks this class for packages
            // under its own.
            if (w.length != 2) {
                return false;
            }
            mPackageFiles.accept(w[1]);
            return true;
        }
        if (w.length > 0 && w[0].equals("process-exit")) {
            return applyProcessExit(line.trim());
        }
        if (w.length > 0 && w[0].equals("start-failed")) {
            String[] f = line.trim().split(" ", 5);
            if (f.length != 5) {
                return false;
            }
            long asked;
            try {
                asked = Long.parseLong(f[3]);
            } catch (NumberFormatException e) {
                return false;
            }
            ProcessListener l = mProcessListener;
            if (l != null) {
                l.onStartFailed(new ProcessKey(f[1], f[2]), asked, f[4]);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("package-stopped")) {
            if (w.length != 4) {
                return false;
            }
            long number;
            try {
                number = Long.parseLong(w[2]);
            } catch (NumberFormatException e) {
                return false;
            }
            ProcessListener l = mProcessListener;
            if (w[1].equals("-")) {
                mStops.known(number);
            } else if (l != null) {
                l.onPackageStopped(w[1], number, w[3]);
            } else {
                mStops.stopped(w[1], number, !ServiceRestart.jobsGoOn(w[3]), List.of());
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("memory")) {
            ProcessListener l = mProcessListener;
            if (w.length != 2 || !(w[1].equals("low") || w[1].equals("normal"))) {
                return false;
            }
            if (l != null) {
                l.onLowMemory(w[1].equals("low"));
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("process-limits")) {
            ProcessListener l = mProcessListener;
            if (w.length != 4) {
                return false;
            }
            ProcessRanking.Limits limits = new ProcessRanking.Limits(Integer.parseInt(w[1]),
                    Integer.parseInt(w[2]), Long.parseLong(w[3]));
            if (l != null) {
                l.onProcessLimits(limits);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("process-windows")) {
            ProcessListener l = mProcessListener;
            if (w.length != 2 || !(w[1].equals("own") || w[1].equals("main"))) {
                return false;
            }
            if (l != null) {
                l.onOwnWindows(w[1].equals("own"));
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("task-windows")) {
            ProcessListener l = mProcessListener;
            if (w.length != 3 || !(w[2].equals("one") || w[2].equals("several"))) {
                return false;
            }
            if (l != null) {
                l.onTaskWindows(w[1], w[2].equals("several"));
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("window-refused")) {
            ProcessListener l = mProcessListener;
            if (w.length != 5) {
                return false;
            }
            try {
                ProcessRun run = ProcessRun.parse(w, 1);
                if (l != null) {
                    l.onWindowRefused(run, w[4]);
                }
            } catch (NumberFormatException e) {
                return false;
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("process-memory")) {
            ProcessListener l = mProcessListener;
            if (w.length != 5) {
                return false;
            }
            ProcessRun run = new ProcessRun(new ProcessKey(w[1], w[2]), Integer.parseInt(w[3]));
            long bytes = Long.parseLong(w[4]);
            if (l != null) {
                l.onProcessMemory(run, bytes);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("window-opened")) {
            ProcessListener l = mProcessListener;
            if (w.length != 5) {
                return false;
            }
            try {
                ProcessRun run = ProcessRun.parse(w, 1);
                if (l != null) {
                    l.onWindowOpened(run, w[4].equals("-") ? null : w[4]);
                }
            } catch (NumberFormatException e) {
                return false;
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("task-config")) {
            TaskConfig c = null;
            ProcessRun run;
            synchronized (this) {
                if (w.length < 5) {
                    return false;
                }
                try {
                    run = ProcessRun.parse(w, 1);
                    if (!(w.length == 5 && w[4].equals("none"))) {
                        c = TaskConfig.parse(w, 4);
                        mTaskConfigs.put(run.anyRun(), c);
                    }
                } catch (NumberFormatException e) {
                    return false;
                }
                mTaskConfigCount.merge(run.anyRun(), 1, Integer::sum);
            }
            for (TaskListener l : listeners()) {
                if (c != null) {
                    l.onTaskConfig(run, c);
                } else {
                    l.onNoTaskWindow(run);
                }
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("window-state")) {
            return applyWindowState(w);
        }
        if (w.length > 0 && w[0].equals("window-input")) {
            ProcessRun run;
            try {
                if (w.length != 4) {
                    return false;
                }
                run = ProcessRun.parse(w, 1);
            } catch (NumberFormatException e) {
                return false;
            }
            for (TaskListener l : listeners()) {
                l.onWindowInput(run);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("close-request")) {
            if (w.length != 5 || !(w[4].equals("keep") || w[4].equals("end"))) {
                return false;
            }
            ProcessRun run;
            try {
                run = ProcessRun.parse(w, 1);
            } catch (NumberFormatException e) {
                return false;
            }
            for (TaskListener l : listeners()) {
                l.onCloseRequest(run, w[4].equals("end"));
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("start-activity")) {
            if (w.length != 5 || !w[3].equals("user")) {
                return false;
            }
            long asked;
            try {
                asked = Long.parseLong(w[4]);
            } catch (NumberFormatException e) {
                return false;
            }
            for (TaskListener l : listeners()) {
                l.onStartActivity(w[1], w[2].equals("-") ? null : w[2], asked);
            }
            return true;
        }
        if (w.length > 0 && w[0].equals("notification-click")) {
            return applyNotificationClick(w);
        }
        if (w.length > 0 && w[0].equals("notification-action")) {
            return applyNotificationAction(w);
        }
        if (w.length > 0 && w[0].equals("shortcut-open")) {
            java.util.function.BiConsumer<String, String> l = mShortcuts;
            String id = null;
            try {
                id = w.length == 3 ? unhex(w[2]) : null;
            } catch (IllegalArgumentException e) {
                // Not an id.
            }
            if (l == null || id == null || id.isEmpty()) {
                return false;
            }
            String chosen = id;
            press(() -> l.accept(w[1], chosen), "andruna-shortcut");
            return true;
        }
        return applyLocked(w);
    }

    /** Hears what the user did with a notification. */
    interface ClickListener {
        void clicked(String packageName, int id, String tag);

        /**
         * The button of the action {@code index}, shown under {@code key},
         * was pressed; {@code text} is what the user typed for it, or null.
         */
        void pressed(String packageName, int id, String tag, int index, int key, String text,
                boolean locked);
    }

    private volatile java.util.function.BiConsumer<String, String> mShortcuts;

    /** {@code l} opens the shortcut the user chose: its package and id (ADR 0251). */
    void setShortcuts(java.util.function.BiConsumer<String, String> l) {
        mShortcuts = l;
    }

    private volatile ClickListener mClicks;

    void setClickListener(ClickListener l) {
        mClicks = l;
    }

    /** Runs {@code r}; what an app's intent makes it throw does not end the system server. */
    private static void press(Runnable r, String name) {
        new Thread(() -> {
            try {
                r.run();
            } catch (RuntimeException e) {
                Slog.w(TAG, name + " failed", e);
            }
        }, name).start();
    }

    private boolean applyNotificationClick(String[] w) {
        ClickListener l = mClicks;
        if (w.length != 4 || l == null) {
            return false;
        }
        int id;
        String tag;
        try {
            id = Integer.parseInt(w[2]);
            tag = unhex(w[3]);
        } catch (IllegalArgumentException e) {
            return false;
        }
        // Not on this thread: what starts may ask sysd, whose lines it reads.
        press(() -> l.clicked(w[1], id, tag), "andruna-notification-click");
        return true;
    }

    private boolean applyNotificationAction(String[] w) {
        ClickListener l = mClicks;
        if (w.length != 8 || l == null
                || !(w[6].equals("locked") || w[6].equals("unlocked"))) {
            return false;
        }
        int id;
        int index;
        int key;
        String tag;
        String text;
        try {
            id = Integer.parseInt(w[2]);
            tag = unhex(w[3]);
            index = Integer.parseInt(w[4]);
            key = Integer.parseUnsignedInt(w[5], 16);
            text = unhex(w[7]);
        } catch (IllegalArgumentException e) {
            return false;
        }
        press(() -> l.pressed(w[1], id, tag, index, key, text, w[6].equals("locked")),
                "andruna-notification-action");
        return true;
    }

    /** A free-text word of a line: UTF-8 in hex, null for "-". */
    private static String unhex(String word) {
        return word.equals("-") ? null : new String(
                java.util.HexFormat.of().parseHex(word), StandardCharsets.UTF_8);
    }

    private boolean applyWindowState(String[] w) {
        Lifecycle.Window state = null;
        for (Lifecycle.Window s : Lifecycle.Window.values()) {
            if (w.length == 5 && s.name().toLowerCase(java.util.Locale.ROOT).equals(w[4])) {
                state = s;
            }
        }
        if (state == null) {
            return false;
        }
        ProcessRun run;
        try {
            run = ProcessRun.parse(w, 1);
        } catch (NumberFormatException e) {
            return false;
        }
        synchronized (this) {
            mWindowStates.put(run.anyRun(), new Shown(run.pid, state));
        }
        for (TaskListener l : listeners()) {
            l.onWindowState(run, state);
        }
        return true;
    }

    private synchronized boolean applyLocked(String[] w) {
        try {
            switch (w[0]) {
                case "andruna-system":
                    if (w.length != 2 || Integer.parseInt(w[1]) != VERSION) {
                        return false;
                    }
                    mHello = true;
                    return true;
                case "display":
                    if (w.length != 5) {
                        return false;
                    }
                    mDisplay = new DisplaySpec(Integer.parseInt(w[1]), Integer.parseInt(w[2]),
                            Integer.parseInt(w[3]), Float.parseFloat(w[4]));
                    notifyAll();
                    return true;
                case "locales":
                    if (w.length != 2) {
                        return false;
                    }
                    mLocales = w[1];
                    if (mLocalesListener != null) {
                        mLocalesListener.accept(mLocales);
                    }
                    return true;
                case "clock":
                    if (w.length != 2) {
                        return false;
                    }
                    mClock = w[1];
                    if (mClockListener != null) {
                        mClockListener.accept(mClock);
                    }
                    return true;
                case "auto-time":
                    if (w.length != 3) {
                        return false;
                    }
                    mAutoTime = w[1].equals("1");
                    mAutoTimeZone = w[2].equals("1");
                    if (mAutoTimeListener != null) {
                        mAutoTimeListener.run();
                    }
                    return true;
                case "network": {
                    List<NetworkState> n = NetworkState.parse(w);
                    if (n == null) {
                        return false;
                    }
                    mNetworks = n;
                    for (java.util.function.Consumer<List<NetworkState>> l : mNetworkListeners) {
                        l.accept(n);
                    }
                    return true;
                }
                case "network-app": {
                    // network-app <join> <package>, then as "network".
                    if (w.length < 4) {
                        return false;
                    }
                    int join = Integer.parseUnsignedInt(w[1]);
                    String[] rest = Arrays.copyOfRange(w, 2, w.length);
                    List<NetworkState> n = NetworkState.parse(rest);
                    if (n == null || n.size() > 1) {
                        return false;
                    }
                    java.util.function.BiConsumer<Integer, NetworkState> l = mJoinedListener;
                    if (l != null) {
                        l.accept(join, n.isEmpty() ? null : n.get(0));
                    }
                    return true;
                }
                case "network-others": {
                    List<NetworkState> n = NetworkState.parse(w);
                    if (n == null) {
                        return false;
                    }
                    mOtherNetworks = n;
                    // Before the first networks there is nobody to tell.
                    if (mNetworks != null) {
                        for (java.util.function.Consumer<List<NetworkState>> l : mNetworkListeners) {
                            l.accept(mNetworks);
                        }
                    }
                    return true;
                }
                case "proxy": {
                    if (w.length != 5) {
                        return false;
                    }
                    ProxySpec p = new ProxySpec(w[1].equals("-") ? null : w[1],
                            Integer.parseInt(w[2]),
                            w[3].equals("-") ? new String[0] : w[3].split(","),
                            w[4].equals("-") ? null : w[4]);
                    boolean changed = mProxy != null && !p.same(mProxy);
                    mProxy = p;
                    Runnable l = sProxyListener;
                    if (changed && l != null) {
                        new Thread(l, "andruna-proxy-change").start();
                    }
                    return true;
                }
                case "netstats-answer":
                    // The PC's traffic counters (ADR 0155).
                    return NetworkStatsService.onAnswer(w);
                case "proxy-answer": {
                    if (w.length < 3) {
                        return false;
                    }
                    StringBuilder b = new StringBuilder();
                    for (int i = 2; i < w.length; i++) {
                        if (i > 2) {
                            b.append(' ');
                        }
                        b.append(w[i]);
                    }
                    ProxyService.onAnswer(Long.parseLong(w[1]), b.toString());
                    return true;
                }
                case "wifi":
                    if (w.length != 3) {
                        return false;
                    }
                    mWifi = new WifiSpec(w[1], w[2].equals("-") ? null : w[2]);
                    notifyAll();
                    if (mWifiListener != null) {
                        mWifiListener.run();
                    }
                    return true;
                case "media-button": {
                    // Windows' media controls for a package's shown session
                    // (ADR 0133): the Android key code.
                    if (w.length != 3) {
                        return false;
                    }
                    java.util.function.BiConsumer<String, Integer> h = sMediaButtons;
                    if (h != null) {
                        final String pkg = w[1];
                        final int code = Integer.parseInt(w[2]);
                        new Thread(() -> h.accept(pkg, code), "andruna-media-button").start();
                    }
                    return true;
                }
                case "power":
                    if (w.length != 4) {
                        return false;
                    }
                    mPower = new PowerSpec(w[1].equals("ac"),
                            w[2].equals("-") ? -1 : Integer.parseInt(w[2]), w[3].equals("saver"));
                    return true;                case "features": {
                    if (w.length != 2) {
                        return false;
                    }
                    mFeatures = w[1].equals("-") ? new ArrayList<>()
                            : new ArrayList<>(Arrays.asList(w[1].split(",")));
                    mFeaturesKnown = true;
                    notifyAll();
                    return true;
                }
                case "bluetooth": {
                    if (w.length != 4) {
                        return false;
                    }
                    mBluetooth = new BluetoothSpec(w[1], w[2].equals("le"),
                            w[3].equals("classic"));
                    return true;
                }
                case "package": {
                    if (w.length < 4 || w.length > 6) {
                        return false;
                    }
                    List<String> granted = w[3].equals("-") ? new ArrayList<>()
                            : Arrays.asList(w[3].split(","));
                    List<String> rationale = w.length < 5 || w[4].equals("-")
                            ? new ArrayList<>() : Arrays.asList(w[4].split(","));
                    List<String> ops = w.length < 6 || w[5].equals("-")
                            ? new ArrayList<>() : Arrays.asList(w[5].split(","));
                    Pkg before = mPackages.put(w[1], new Pkg(w[1], Integer.parseInt(w[2]),
                            granted, rationale, ops));
                    // The modes of the runtime permissions' ops follow them.
                    if (before == null
                            || !before.ops.equals(ops) || !before.granted.equals(granted)) {
                        opsChanged(w[1]);
                    }
                    if (before != null && !granted.contains(POST_NOTIFICATIONS)
                            && before.granted.contains(POST_NOTIFICATIONS)) {
                        mNotificationsOff.accept(w[1]);
                    }
                    return true;
                }
                case "launch": {
                    boolean background = w.length == 8 && w[7].equals("background");
                    if (w.length != 7 && !background) {
                        return false;
                    }
                    long seq = Long.parseLong(w[1]);
                    String activity = w[6].equals("-") ? null : w[6];
                    long stops = Long.parseLong(w[5]);
                    int uid = Integer.parseInt(w[4]);
                    if (!mPackages.containsKey(w[2])
                            && !android.os.Process.isIsolatedUid(uid)) {
                        mPackages.put(w[2], new Pkg(w[2], uid, new ArrayList<>()));
                    }
                    mLaunches.add(seq, uid,
                            new Launch(seq, new ProcessKey(w[2], w[3]), uid, activity, background,
                                    stops));
                    return true;
                }
                case "broker": {
                    if (w.length != 2) {
                        return false;
                    }
                    long handle = Long.parseLong(w[1]);
                    try {
                        Broker.connect(handle);
                        reply("broker connected");
                    } catch (java.io.IOException e) {
                        Slog.w(TAG, "cannot open the broker channel", e);
                        reply("broker failed " + e.getMessage());
                    }
                    return true;
                }
                case "open-link": {
                    // Its own thread: the app's process may have to bind first.
                    final Links links = mLinks;
                    if (w.length != 4 || links == null) {
                        return false;
                    }
                    final String seq = w[1];
                    final List<String> pkgs = List.of(w[2].split(","));
                    final String uri = w[3];
                    new Thread(() -> {
                        String answer;
                        try {
                            answer = links.open(pkgs, uri);
                        } catch (RuntimeException e) {
                            // Without its message, which may have the URI.
                            Slog.w(TAG, "open-link: " + e.getClass().getName());
                            answer = "none";
                        }
                        reply("link " + seq + " " + answer);
                    }, "andruna-link").start();
                    return true;
                }
                case "dump-views": {
                    // A test instance's sysd asks for the view hierarchy of
                    // a package's windows (the app sweep's scripts).
                    if (w.length != 3) {
                        return false;
                    }
                    final String seq = w[1];
                    final String pkg = w[2];
                    new Thread(() -> {
                        String dump = WindowSession.dumpViews(pkg, 5000);
                        if (dump == null) {
                            reply("views " + seq + " 0 0 -");
                            return;
                        }
                        // In parts below sysd's line limit (64 KiB).
                        String b64 = java.util.Base64.getEncoder().encodeToString(
                                dump.getBytes(StandardCharsets.UTF_8));
                        int part = 48 * 1024;
                        int count = Math.max(1, (b64.length() + part - 1) / part);
                        for (int i = 0; i < count; i++) {
                            String chunk = b64.substring(i * part,
                                    Math.min(b64.length(), (i + 1) * part));
                            reply("views " + seq + " " + i + " " + count + " "
                                    + (chunk.isEmpty() ? "-" : chunk));
                        }
                    }, "andruna-dump-views").start();
                    return true;
                }
                case "window-closed": {
                    ProcessRun run = ProcessRun.parse(w, 1);
                    ProcessRun window = run.anyRun();
                    Shown shown = mWindowStates.get(window);
                    // Not that of the next process's window.
                    if (shown != null && (shown.pid == 0 || shown.pid == run.pid)) {
                        mWindowStates.remove(window);
                    }
                    WindowSession.KEYBOARD.closed(run);
                    for (java.util.function.Consumer<ProcessRun> l : mWindowClosedListeners) {
                        l.accept(run);
                    }
                    if (run.window != AppWindows.FIRST) {
                        // Its number is not used again.
                        mTaskDisplays.remove(window);
                        mTaskConfigs.remove(window);
                        mTaskConfigCount.remove(window);
                    }
                    boolean taken = TaskWindows.INSTANCE.apply(w);
                    ProcessListener l = mProcessListener;
                    if (taken && l != null) {
                        l.onWindowClosed(run);
                    }
                    return taken;
                }
                case "keyboard":
                    // Windows' touch keyboard (ADR 0271).
                    return WindowSession.KEYBOARD.apply(w);
                case "window":
                case "input-channel":
                case "surface":
                case "child-input":
                    // The task windows of the window service (ADR 0085,
                    // ADR 0108).
                    return TaskWindows.INSTANCE.apply(w);
                default:
                    return false;
            }
        } catch (NumberFormatException e) {
            return false;
        }
    }

    public synchronized boolean hello() {
        return mHello;
    }

    /**
     * Takes the launch {@code seq} for an attaching process of {@code uid}
     * (each matches one attach), waiting for its line when the reader has
     * not come to it yet; null when there is none for it.
     */
    public Launch takeLaunch(long seq, int uid) {
        return mLaunches.await(seq, uid, LAUNCH_LINE_MS);
    }

    /** The PC's hardware features as sysd measured them at start (ADR 0138). */
    public synchronized List<String> features() {
        return new ArrayList<>(mFeatures);
    }

    /**
     * {@link #features()}, waiting at most {@code waitMs} for sysd's line:
     * for what is decided once, at the start.
     */
    synchronized List<String> awaitFeatures(long waitMs) {
        long end = System.currentTimeMillis() + waitMs;
        while (!mFeaturesKnown) {
            long left = end - System.currentTimeMillis();
            if (left <= 0) {
                break;
            }
            try {
                wait(left);
            } catch (InterruptedException e) {
                break;
            }
        }
        return features();
    }

    /** The PC's Bluetooth radio as sysd reported it at start (ADR 0135). */
    public synchronized BluetoothSpec bluetooth() {
        return mBluetooth;
    }

    public synchronized Pkg pkg(String name) {
        return mPackages.get(name);
    }

    /**
     * Adds permissions sysd just granted to {@code name} (ADR 0134); sysd's
     * next package line says the same.
     */
    public synchronized void addGranted(String name, List<String> permissions) {
        Pkg p = mPackages.get(name);
        if (p == null || permissions.isEmpty()) {
            return;
        }
        List<String> granted = new ArrayList<>(p.granted);
        List<String> rationale = new ArrayList<>(p.rationale);
        for (String s : permissions) {
            if (!granted.contains(s)) {
                granted.add(s);
            }
            rationale.remove(s);
        }
        mPackages.put(name, new Pkg(name, p.uid, granted, rationale, p.ops));
        opsChanged(name);
    }

    /**
     * Adds the app op of a special app access the user just allowed for
     * {@code name} (ADR 0146); sysd's next package line says the same.
     */
    public synchronized void addAllowedOp(String name, String op) {
        Pkg p = mPackages.get(name);
        if (p == null || p.ops.contains(op)) {
            return;
        }
        List<String> ops = new ArrayList<>(p.ops);
        ops.add(op);
        mPackages.put(name, new Pkg(name, p.uid, p.granted, p.rationale, ops));
        opsChanged(name);
    }

    /**
     * Apps cache app op modes (AppOpsManager's IpcDataCache): a mode that
     * changed is told, as Android's AppOpsService does on every change.
     */
    private void opsChanged(String packageName) {
        android.app.AppOpsManager.invalidateAppOpModeCache();
        mOpsChanged.accept(packageName);
    }

    private volatile java.util.function.Consumer<String> mOpsChanged = p -> { };

    /** {@code l} is told a package whose app op modes may have changed; it must not block. */
    void setOpsListener(java.util.function.Consumer<String> l) {
        mOpsChanged = l;
    }

    /** The names of the packages sysd announced. */
    public synchronized List<String> packageNames() {
        return new ArrayList<>(mPackages.keySet());
    }

    /** The packages that run as {@code uid}. */
    public synchronized List<Pkg> packagesForUid(int uid) {
        List<Pkg> out = new ArrayList<>();
        for (Pkg p : mPackages.values()) {
            if (p.uid == uid) {
                out.add(p);
            }
        }
        return out;
    }

    /** The display; waits for sysd's line (it comes first, after hello). */
    public synchronized DisplaySpec display() {
        long end = System.currentTimeMillis() + 10_000;
        while (mDisplay == null && System.currentTimeMillis() < end) {
            try {
                wait(500);
            } catch (InterruptedException e) {
                break;
            }
        }
        return mDisplay;
    }

    /** What {@code all} has for the first window of the process {@code key} that is in it. */
    private static <V> V firstOf(Map<ProcessRun, V> all, ProcessKey key) {
        V first = null;
        int number = Integer.MAX_VALUE;
        for (Map.Entry<ProcessRun, V> e : all.entrySet()) {
            if (e.getKey().key.equals(key) && e.getKey().window < number) {
                number = e.getKey().window;
                first = e.getValue();
            }
        }
        return first;
    }

    /** The monitor of the process's first task window, else the primary display. */
    synchronized DisplaySpec displayFor(ProcessKey key) {
        DisplaySpec d = key != null ? firstOf(mTaskDisplays, key) : null;
        return d != null ? d : mDisplay;
    }

    /** The monitor of the task window {@code run}, else the primary display. */
    synchronized DisplaySpec displayFor(ProcessRun run) {
        DisplaySpec d = mTaskDisplays.get(run.anyRun());
        return d != null ? d : displayFor(run.key);
    }

    /** The configuration of the process's first task window, or null when it has none. */
    synchronized TaskConfig taskConfig(ProcessKey key) {
        return key != null ? firstOf(mTaskConfigs, key) : null;
    }

    /** The configuration of the task window {@code run}, or null when it has none. */
    synchronized TaskConfig taskConfig(ProcessRun run) {
        return mTaskConfigs.get(run.anyRun());
    }

    /** How many task configuration lines arrived for the window {@code run}. */
    synchronized int taskConfigCount(ProcessRun run) {
        return mTaskConfigCount.getOrDefault(run.anyRun(), 0);
    }

    /**
     * How Windows shows the task window {@code run}; visible until sysd said
     * so, and without a window.
     */
    synchronized Lifecycle.Window windowState(ProcessRun run) {
        Shown s = mWindowStates.get(run.anyRun());
        return s != null ? s.state : Lifecycle.Window.VISIBLE;
    }

    /** The most visible state of the windows of the process {@code key}. */
    synchronized Lifecycle.Window windowState(ProcessKey key) {
        Lifecycle.Window best = null;
        for (Map.Entry<ProcessRun, Shown> e : mWindowStates.entrySet()) {
            Lifecycle.Window w = e.getValue().state;
            if (e.getKey().key.equals(key) && (best == null || w.compareTo(best) < 0)) {
                best = w;
            }
        }
        return best != null ? best : Lifecycle.Window.VISIBLE;
    }

    /** How long {@link #end} waits for the disk; less than sysd waits (SERVER_WAIT). */
    private static final long END_MS = 4_000;

    /** Ends the process once what the services keep is on disk. */
    static void end(int code) {
        if (!StateWriter.SYSTEM.flush(END_MS)) {
            Slog.w(TAG, "the last changes of the services are not on disk");
        }
        System.exit(code);
    }

    /** Reads standard input until it closes (sysd ended). */
    public void startReader() {
        Thread t = new Thread(() -> {
            try {
                ControlLines.read(new FileInputStream(FileDescriptor.in), this::apply,
                        kind -> Slog.w(TAG, "control line not understood: " + kind));
            } catch (Exception e) {
                Slog.w(TAG, "control channel failed", e);
            }
            // sysd is gone: the job object ends this process; end it now.
            Slog.i(TAG, "control channel closed");
            ExitRecords exits = mExits;
            if (exits != null) {
                exits.finishEnded();
            }
            end(0);
        }, "andruna-control");
        t.setDaemon(true);
        t.start();
    }
}
