package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.IActivityClientController;
import android.app.IActivityTaskManager;
import android.app.IApplicationThread;
import android.app.ProfilerInfo;
import android.app.ResultInfo;
import android.app.servertransaction.ActivityConfigurationChangeItem;
import android.app.servertransaction.ActivityResultItem;
import android.app.servertransaction.ActivityRelaunchItem;
import android.app.servertransaction.ClientTransaction;
import android.app.servertransaction.ClientTransactionItem;
import android.app.servertransaction.ConfigurationChangeItem;
import android.app.servertransaction.DestroyActivityItem;
import android.app.servertransaction.LaunchActivityItem;
import android.app.servertransaction.NewIntentItem;
import android.app.servertransaction.PauseActivityItem;
import android.app.servertransaction.ResumeActivityItem;
import android.app.servertransaction.StartActivityItem;
import android.app.servertransaction.StopActivityItem;
import android.app.servertransaction.TopResumedActivityChangeItem;
import android.content.ComponentName;
import android.content.Context;
import android.content.IIntentSender;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ConfigurationInfo;
import android.content.pm.ParceledListSlice;
import android.content.pm.ResolveInfo;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.graphics.Rect;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.MergedConfiguration;
import android.util.Slog;
import android.view.Display;
import android.window.ActivityWindowInfo;
import android.window.SizeConfigurationBuckets;

import com.android.internal.content.ReferrerIntent;

import org.andruna.server.ActivityStarts.Origin;
import org.andruna.server.gen.UnsupportedIActivityTaskManager;

import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.function.Supplier;

/**
 * {@code activity_task}: starts activities in attached app processes the
 * way ActivityTaskSupervisor.realStartActivityLocked does, with one
 * ClientTransaction holding a LaunchActivityItem and a ResumeActivityItem,
 * and keeps the activities' records for {@link ActivityClientController}.
 *
 * <p>Each activity runs in its package's task window (ADR 0088): before
 * the launch, its window attributes (resizeability, minimum size,
 * orientation, aspect limits, target SDK) go to sysd, which applies them
 * to the window and answers with the window's configuration; the activity
 * is launched with that configuration as its override configuration on
 * top of its monitor's global configuration. Later changes of the window
 * (resizes, another monitor) reach the activity as Android delivers them:
 * a new process configuration when the monitor changed, then
 * onConfigurationChanged or a relaunch per {@link ConfigChanges}.
 *
 * <p>What an activity should do follows from the back stack and from its
 * window: {@link Lifecycle} resumes, pauses, stops and destroys the
 * activities, and all lifecycle transactions go out from here, under this
 * object's lock.
 *
 * <p>Every start goes one way ({@link #start}): the calls of apps
 * (startActivity, startActivities, startActivityIntentSender), pending
 * intents ({@link #startPendingIntent}), and what the user starts
 * ({@link #openApp}, {@link #startByUser}). The intent is resolved, the
 * start checked (exported, permission, and that the user sees who asks),
 * and {@link ActivityStarts} picks the task as the launch mode and the
 * flags say. An activity shows in a window of its own process, each task in
 * its own ({@link AppWindows}, ADR 0270); without a process sysd starts one,
 * and the activity waits for it. An activity
 * of another app in the caller's task pauses the caller, and finishing it
 * brings the caller's window forward with the result.
 *
 * <p>Some intents something of the system answers: the Storage Access
 * Framework's pickers ({@link Pickers}), requests for permissions, the
 * credential confirmation, URIs no app handles, which go to Windows'
 * handler ({@link UriHandoff}, ADR 0160), and the home screen, which is
 * Windows' desktop: the caller's task goes to the back (ADR 0233). One that
 * several other apps
 * handle is not started yet (there is no chooser): the caller gets
 * {@code START_INTENT_NOT_RESOLVED} (ActivityNotFoundException) and the
 * call is counted. Other methods: Android's unsupported path.
 *
 * <p>When the last activity in a window finished, sysd closes the window; the
 * process goes on without one after its last.
 */
public final class ActivityTaskManagerService extends UnsupportedIActivityTaskManager
        implements Control.TaskListener {
    public static final String NAME = "activity_task";
    private static final String TAG = "AndrunaActivityTask";
    /** How long a launch waits for sysd's answer with the window's configuration. */
    private static final long TASK_CONFIG_WAIT_MS = 2000;
    /**
     * How long the last activity may take to be destroyed before its window
     * closes anyway. Until then another activity can still take the window.
     */
    private static final long DESTROY_WAIT_MS = 800;
    /** How long an activity waits for its process; then its caller's result is canceled. */
    private static final long PROCESS_WAIT_MS = 60_000;
    /**
     * How long an app counts as seen after an activity of it started or
     * finished, or its process ended in sight.
     */
    private static final long SEEN_MS = 10_000;

    /**
     * How long activities wait for a further window of their process; longer
     * than sysd waits for the app to open it (ADR 0270).
     */
    private static final long WINDOW_WAIT_MS = 15_000;

    /** One activity: its token is the Binder the app knows it by. */
    public static final class ActivityRecord {
        public final IBinder token = new Binder();
        public final ComponentName component;
        public final ActivityInfo info;
        public final int uid;
        /** The process it runs in, which its manifest names (ADR 0262). */
        final ProcessKey process;
        /** The id of its process; {@link Tasks#NO_PROCESS} and null until that attached. */
        public volatile int pid;
        /** The window of the process it shows in ({@link AppWindows}). */
        volatile int window;
        public volatile IApplicationThread app;
        /**
         * Its state, and the order of what is sent to it.
         */
        final ActivityLife life = new ActivityLife();
        /** Nothing below it shows through. */
        boolean opaque;
        /** What its instance saved when it stopped, for a new one. */
        Bundle state;
        PersistableBundle persistentState;
        /** System dialogs and settings open in front of it: it stays paused. */
        int holds;
        /** Windows' handler it opened, until the user comes back; or null. */
        Lifecycle.Handoff handoff;
        /** The number of the configuration it has ({@link #mConfigurations}). */
        int configuration = -1;
        /** When its launch goes on without the window's answer; 0: not asked yet. */
        long prepareUntil;
        /** The configuration lines received when the window was asked. */
        int configsSeen;
        /** When its changed window attributes went to the window last, while it was resumed. */
        long reshapedAt = -Lifecycle.RESHAPE_INTERVAL_MS;
        /** Its place among the launches of all activities, the last one highest; 0: none yet. */
        long launch;
        /** What the activity has: its process's global configuration and its override. */
        Configuration global;
        Configuration override;
        /** The size buckets the app reported (reportSizeConfigurations). */
        SizeConfigurationBuckets buckets;
        /** What it is started with. */
        final Intent intent;
        /** The app that started it; null for the user. */
        final int launchedFromUid;
        final String launchedFromPackage;
        /** It finishes once the user leaves it (FLAG_ACTIVITY_NO_HISTORY). */
        final boolean noHistory;
        /** Later intents for it, delivered before it resumes (onNewIntent). */
        final List<ReferrerIntent> newIntents = new ArrayList<>();
        /** Where a result goes (startActivityForResult), or null. */
        ActivityRecord resultTo;
        String resultWho;
        int requestCode = -1;
        /** This is no activity: the system itself waits for a result ({@link #answerTo}). */
        SystemAnswer systemAnswer;
        /** Results for this activity, delivered when it resumes. */
        final List<ResultInfo> results = new ArrayList<>();
        /** The addresses its intents and results grant it, given with their delivery. */
        final List<UriGrants.Needed> grants = new ArrayList<>();
        /** The orientation the activity asked for (setRequestedOrientation), else its manifest's. */
        int requestedOrientation;
        /** The opening whose size its window keeps (ADR 0293); 0: none yet. */
        long hold;
        /** The {@link #hold} that {@link #override} has the size of. */
        long sizedHold;
        /** The task description the activity set (title, icon, colors), or null. */
        ActivityManager.TaskDescription taskDescription;

        ActivityRecord(ActivityInfo info, Intent intent, int launchedFromUid,
                String launchedFromPackage, ProcessKey key, AppProcess process) {
            this.process = key;
            this.component = new ComponentName(info.packageName, info.name);
            this.info = info;
            this.intent = intent;
            this.launchedFromUid = launchedFromUid;
            this.launchedFromPackage = launchedFromPackage;
            this.noHistory = (intent.getFlags() & Intent.FLAG_ACTIVITY_NO_HISTORY) != 0
                    || (info.flags & ActivityInfo.FLAG_NO_HISTORY) != 0;
            this.uid = info.applicationInfo.uid;
            this.pid = process != null ? process.pid : Tasks.NO_PROCESS;
            this.app = process != null ? process.app : null;
            this.requestedOrientation = info.screenOrientation;
            this.opaque = Translucency.opaque(info);
        }

        /** The last stop when it was last started ({@link PackageStops#now}). */
        long asked;

        /** What its launch took along, until the app answers: a new process gets it again. */
        private final List<ResultInfo> launchResults = new ArrayList<>();
        private final List<ReferrerIntent> launchIntents = new ArrayList<>();
        private final List<UriGrants.Needed> launchGrants = new ArrayList<>();

        /** It is launched: what waits for it is remembered. */
        void launching() {
            answered();
            launchResults.addAll(results);
            launchIntents.addAll(newIntents);
            launchGrants.addAll(grants);
        }

        /** The last {@link #request} it waits for. */
        private long request;

        /** The app has it. */
        void answered() {
            launchResults.clear();
            launchIntents.clear();
            launchGrants.clear();
        }

        /** Its process ended before it handled the launch: it waits for a new one. */
        void waitAgain() {
            app = null;
            pid = Tasks.NO_PROCESS;
            window = AppWindows.NONE;
            configuration = -1;
            prepareUntil = 0;
            configsSeen = 0;
            launch = 0;
            global = null;
            override = null;
            buckets = null;
            hold = 0;
            sizedHold = 0;
            results.addAll(0, launchResults);
            newIntents.addAll(0, launchIntents);
            grants.addAll(0, launchGrants);
            answered();
        }

        /** Its process and window, for sysd's lines; only once that attached. */
        ProcessRun run() {
            return new ProcessRun(process, pid,
                    window == AppWindows.NONE ? AppWindows.FIRST : window);
        }

        Configuration merged() {
            Configuration c = new Configuration(global);
            c.updateFrom(override);
            return c;
        }
    }

    /** An attached app process that sysd started with a window. */
    private static final class AppProcess implements ProcessTable.Process {
        final ProcessKey key;
        final boolean main;
        final IApplicationThread app;
        final int pid;

        AppProcess(ProcessRecord p) {
            this.key = p.key;
            this.main = p.isMain();
            this.app = p.thread;
            this.pid = p.pid;
        }

        @Override
        public ProcessKey key() {
            return key;
        }

        @Override
        public int pid() {
            return pid;
        }

        @Override
        public boolean isMain() {
            return main;
        }
    }

    /** The activities that are not destroyed, by token. */
    private final Map<IBinder, ActivityRecord> mActivities = new HashMap<>();
    /** The back stacks; with {@code this} held. */
    private final Tasks<ActivityRecord> mTasks = new Tasks<>();
    private final ActivityStarts<ActivityRecord> mStarts = new ActivityStarts<>(mTasks);
    /** The processes with a window. */
    private final ProcessTable<AppProcess> mProcesses = new ProcessTable<>();
    /** The activities sysd was asked to start processes for. */
    private final Map<ProcessKey, Set<String>> mRequested = new HashMap<>();
    /** When an activity of each app was started or finished last, by uid. */
    private final Map<Integer, Long> mSeen = new HashMap<>();
    /** The window attributes sysd got last for each window. */
    private final Map<ProcessRun, String> mWindowAttributes = new HashMap<>();
    /** The last {@link ActivityRecord#hold} given. */
    private long mHolds;
    /** The windows of the processes; with {@code this} held. */
    private final AppWindows mWindows = new AppWindows();
    /** The packages whose tasks have windows of their own (ADR 0270). */
    private final Set<String> mSeveral = new HashSet<>();
    /** Runs after an activity changed its state: the process states follow. */
    private volatile Runnable mStateListener = () -> {};
    /**
     * Counts the configurations of each package: up with each change of a
     * window's configuration and of its languages. An activity with an
     * older number is brought to the new one, whenever the change came.
     */
    private final Map<String, Integer> mConfigurations = new HashMap<>();
    private final AppSide mApp = new AppSide();
    private final Lifecycle<ActivityRecord> mLifecycle = new Lifecycle<>(mApp);
    /** Runs {@link #inOrder}. */
    private final java.util.concurrent.Executor mUserStarts = Executors.newSingleThreadExecutor(
            r -> new Thread(r, "user-starts"));
    /** Closes windows whose last activity takes long to be destroyed. */
    private final ScheduledExecutorService mTimer = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "activity-tasks");
                t.setDaemon(true);
                return t;
            });
    /** The title and icon of each window, to sysd (ADR 0270). */
    private final TaskTitles mTitles = new TaskTitles(Control::reply);
    /** The task windows' title bar colors, to sysd (ADR 0166). */
    private final CaptionColors mCaptions = new CaptionColors(Control::reply);
    /**
     * The configuration of a process, and the window it follows with the
     * override configuration of that window which it is made from. The two
     * go to the app together, as Android's WindowState reads them with the
     * window manager's lock held: the size of one resize with the process
     * of the one before would reach an activity ahead of its process.
     */
    static final class Given {
        final Configuration process;
        /** Null when the process follows no window; {@link #override} is too. */
        final ProcessRun window;
        final Configuration override;

        Given(Configuration process, ProcessRun window, Configuration override) {
            this.process = process;
            this.window = window;
            this.override = override;
        }
    }

    /**
     * What each app process was given last, by its id. Only {@link #follow}
     * and {@link #bindConfiguration} make one, with the lock held, so that a
     * newer number is never on older sizes; the window service passes it on.
     */
    private static final Map<Integer, Given> PROCESS_CONFIG = new ConcurrentHashMap<>();
    /**
     * The override configuration of each activity that keeps its size (ADR
     * 0293), by its token: its windows have that one while another activity
     * has the task window in another size.
     */
    private static final Map<IBinder, Configuration> HELD_CONFIG = new ConcurrentHashMap<>();
    /** {@link ActivityRecord#launch} of the last launch. */
    private long mLaunches;
    private final ActivityClientController mClient;
    private final Coverage mCoverage;
    private final Control mControl;
    private Pickers mPickers;
    private volatile TextToSpeechManagerService mSpeech;
    private volatile AutofillManagerService mAutofill;
    private UriGrants mUriGrants;
    private PermissionRequests mPermissionRequests;
    private ConfirmCredential mConfirmCredential;
    private Packages mPackages;
    private EmptyProcesses mEmptyProcesses;
    private volatile RemovedTasks mRemovedTasks = (pkg, base) -> {};
    private volatile ClosedApps mClosedApps = (pkg, closed) -> {};

    /** Hears that a process has no activity left and loses its window. */
    interface EmptyProcesses {
        void activitiesGone(String packageName, int pid);
    }

    /**
     * Hears that a task of {@code packageName} was removed (its window was
     * closed, or finishAndRemoveTask); {@code baseIntent} is the intent of
     * its root activity (ActivityTaskSupervisor.cleanUpRemovedTask).
     */
    interface RemovedTasks {
        void taskRemoved(String packageName, Intent baseIntent);
    }

    /**
     * Hears that the user closed the last window of {@code packageName} and
     * wants it ended ({@code closed}, ADR 0291), or that an activity of it
     * starts again. Called with the lock held.
     */
    interface ClosedApps {
        void closed(String packageName, boolean closed);
    }

    public ActivityTaskManagerService(Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mClient = new ActivityClientController(this);
        mCoverage = new Coverage(NAME, getClass(), IActivityTaskManager.Stub.class);
        control.addTaskListener(this);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    public ActivityClientController client() {
        return mClient;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** Where startActivity resolves activities. */
    void setPackages(Packages packages) {
        mPackages = packages;
    }

    /** Keeps the processes whose last activity finished (the activity manager). */
    void setStateListener(Runnable listener) {
        mStateListener = listener;
    }

    void setEmptyProcesses(EmptyProcesses processes) {
        mEmptyProcesses = processes;
    }

    /** Tells the services of a package whose task was removed (onTaskRemoved). */
    void setRemovedTasks(RemovedTasks tasks) {
        mRemovedTasks = tasks;
    }

    void setClosedApps(ClosedApps apps) {
        mClosedApps = apps;
    }

    /** The root activity of {@code r}'s task, or null. Locked. */
    private ActivityRecord taskRoot(ActivityRecord r) {
        Tasks.Task<ActivityRecord> t = mTasks.taskOf(r);
        return t != null ? t.root() : null;
    }

    /** Keeps the addresses intents grant to the activities they start (ADR 0196). */
    void setUriGrants(UriGrants grants) {
        mUriGrants = grants;
    }

    /** Answers the pickers' intents with sysd's file dialog. */
    /** Takes what apps answer to the {@code autofill} service (ADR 0208). */
    void setAutofill(AutofillManagerService autofill) {
        mAutofill = autofill;
    }

    /** An activity's views, which the {@code autofill} service asked for. */
    @Override
    public void reportAssistContextExtras(IBinder assistToken, Bundle extras,
            android.app.assist.AssistStructure structure,
            android.app.assist.AssistContent content, android.net.Uri referrer) {
        AutofillManagerService autofill = mAutofill;
        if (autofill != null) {
            autofill.onStructure(assistToken, structure);
        }
    }

    /** What answers {@code ACTION_CHECK_TTS_DATA} (ADR 0239). */
    void setSpeech(TextToSpeechManagerService speech) {
        mSpeech = speech;
    }

    private volatile MediaRequests mMediaRequests;

    /** What asks the user about other apps' media (ADR 0255). */
    void setMediaRequests(MediaRequests requests) {
        mMediaRequests = requests;
    }

    void setPickers(Pickers pickers) {
        mPickers = pickers;
    }

    /** Answers requestPermissions with sysd's permission dialog (ADR 0134). */
    void setPermissionRequests(PermissionRequests requests) {
        mPermissionRequests = requests;
    }

    private volatile InstallRequests mInstallRequests;

    /** Answers the installs and uninstalls apps ask for (ADR 0211). */
    void setInstallRequests(InstallRequests requests) {
        requests.setActivities(new InstallRequests.Activities() {
            @Override
            public boolean hold(ActivityRecord page) {
                return ActivityTaskManagerService.this.hold(page);
            }

            @Override
            public void release(ActivityRecord page) {
                ActivityTaskManagerService.this.release(page);
            }

            @Override
            public void deliverResult(ActivityRecord r, String who, int requestCode,
                    int resultCode, Intent data) {
                ActivityTaskManagerService.this.deliverResult(r, who, requestCode, resultCode,
                        data);
            }
        });
        mInstallRequests = requests;
    }

    private volatile WindowsShare mWindowsShare;

    /** Shows what apps share in Windows' share sheet (ADR 0229). */
    void setWindowsShare(WindowsShare share) {
        mWindowsShare = share;
    }

    private volatile PictureCapture mPictureCapture;

    /** Takes pictures for apps that ask the camera app for one (ADR 0240). */
    void setPictureCapture(PictureCapture capture) {
        mPictureCapture = capture;
    }

    private volatile PrintManagerService mPrinting;

    /** Windows' print dialog for apps that print (ADR 0242). */
    void setPrinting(PrintManagerService printing) {
        mPrinting = printing;
    }

    /** Answers KeyguardManager's credential confirmation with Windows Hello (ADR 0169). */
    void setConfirmCredential(ConfirmCredential confirm) {
        mConfirmCredential = confirm;
    }

    /** {@code RoleManager.ACTION_REQUEST_ROLE}. */
    static final String ACTION_REQUEST_ROLE = "android.app.role.action.REQUEST_ROLE";

    /**
     * Whether {@code intent} asks for what Andruna declines without a
     * screen (ADR 0215): a role (none is available, ADR 0139), becoming
     * a device administrator (Andruna has no device policy) and becoming the
     * device's VPN. Only as the system's screen is asked for: by action,
     * without a component or a package that is installed; the VPN's by its
     * component.
     */
    boolean declined(Intent intent) {
        if (EmptyServices.Vpn.asks(intent)) {
            return true;
        }
        String action = intent.getAction();
        if (!ACTION_REQUEST_ROLE.equals(action)
                && !android.app.admin.DevicePolicyManager.ACTION_ADD_DEVICE_ADMIN.equals(action)) {
            return false;
        }
        String pkg = intent.getPackage();
        return intent.getComponent() == null
                && (pkg == null || mPackages == null || mPackages.uid(pkg) < 0);
    }

    @Override
    public int startActivity(IApplicationThread caller, String callingPackage,
            String callingFeatureId, Intent intent, String resolvedType, IBinder resultTo,
            String resultWho, int requestCode, int flags, ProfilerInfo profilerInfo,
            Bundle options) {
        Callers.enforceNotIsolated("startActivity");
        Intent picker = Chooser.picker(intent);
        if (picker != null) {
            intent = picker;
            resolvedType = picker.getType();
        }
        if (mPickers != null && Pickers.action(intent) != 0) {
            return mPickers.start(callingPackage, intent, resolvedType, resultTo, resultWho,
                    requestCode);
        }
        if (mPermissionRequests != null && PermissionRequests.matches(intent)) {
            return mPermissionRequests.start(callingPackage, intent, resultTo, resultWho,
                    requestCode);
        }
        int uid = Binder.getCallingUid();
        ActivityRecord asker = caller != null ? askerOf(caller, resultTo, uid) : null;
        if (asker != null && closing(asker)) {
            // The user closed the app: it does not come back on its own.
            return ActivityManager.START_ABORTED;
        }
        ActivityRecord source = ownRecord(resultTo, uid);
        ActivityRecord result = requestCode >= 0 ? source : null;
        if (mConfirmCredential != null && ConfirmCredential.matches(intent)) {
            return mConfirmCredential.start(intent, asker, result, resultWho, requestCode);
        }
        if (declined(intent)) {
            // ADR 0215: as the screen of a device that declines finishes
            // at once, without being shown.
            Slog.i(TAG, "startActivity " + (intent.getComponent() != null
                    ? intent.getComponent().flattenToShortString() : intent.getAction())
                    + " from " + callingPackage + ": declined, RESULT_CANCELED");
            if (result != null) {
                deliverResult(result, resultWho, requestCode, Activity.RESULT_CANCELED, null);
            }
            return ActivityManager.START_SUCCESS;
        }
        if (mSpeech != null && SpeechPackage.checksData(intent)) {
            // An engine's activity answers this without a screen (ADR 0239).
            if (result != null) {
                deliverResult(result, resultWho, requestCode, mSpeech.checkResult(),
                        mSpeech.checkData());
            }
            return ActivityManager.START_SUCCESS;
        }
        Callers.checkPackage(mControl, uid, callingPackage);
        Start s = new Start(Origin.APP, uid, callingPackage, uid, intent, resolvedType);
        s.source = source;
        s.result = result;
        s.resultWho = resultWho;
        s.requestCode = requestCode;
        return start(List.of(s));
    }

    @Override
    public int startActivityAsUser(IApplicationThread caller, String callingPackage,
            String callingFeatureId, Intent intent, String resolvedType, IBinder resultTo,
            String resultWho, int requestCode, int flags, ProfilerInfo profilerInfo,
            Bundle options, int userId) {
        // There is one user.
        return startActivity(caller, callingPackage, callingFeatureId, intent, resolvedType,
                resultTo, resultWho, requestCode, flags, profilerInfo, options);
    }

    /**
     * Starts a stack of activities (TaskStackBuilder), the last one on top:
     * it is launched and resumed, the ones before it are created when the
     * user goes back to them. Each is started by the one before it.
     */
    @Override
    public int startActivities(IApplicationThread caller, String callingPackage,
            String callingFeatureId, Intent[] intents, String[] resolvedTypes, IBinder resultTo,
            Bundle options, int userId) {
        Callers.enforceNotIsolated("startActivities");
        int uid = Binder.getCallingUid();
        if (intents == null || intents.length == 0) {
            throw new IllegalArgumentException("intents is empty");
        }
        Callers.checkPackage(mControl, uid, callingPackage);
        ActivityRecord asker = caller != null ? askerOf(caller, resultTo, uid) : null;
        if (asker != null && closing(asker)) {
            return ActivityManager.START_ABORTED;
        }
        List<Start> all = new ArrayList<>();
        for (int i = 0; i < intents.length; i++) {
            all.add(new Start(Origin.APP, uid, callingPackage, uid, intents[i],
                    resolvedTypes != null && i < resolvedTypes.length ? resolvedTypes[i] : null));
        }
        all.get(0).source = ownRecord(resultTo, uid);
        return start(all);
    }

    /** {@code Activity.startIntentSenderForResult}. */
    @Override
    public int startActivityIntentSender(IApplicationThread caller, IIntentSender target,
            IBinder allowlistToken, Intent fillInIntent, String resolvedType, IBinder resultTo,
            String resultWho, int requestCode, int flagsMask, int flagsValues, Bundle options) {
        Callers.enforceNotIsolated("startActivityIntentSender");
        IntentSenders.Sender sender = IntentSenders.of(target);
        if (sender == null) {
            throw new IllegalArgumentException("not a pending intent of this system");
        }
        IntentSenders.Caller by = new IntentSenders.Caller(Binder.getCallingUid());
        by.resultTo = resultTo;
        by.resultWho = resultWho;
        by.requestCode = requestCode;
        by.flagsMask = flagsMask;
        by.flagsValues = flagsValues;
        return sender.dispatch(0, fillInIntent, resolvedType, null, null, by);
    }

    /**
     * Starts the activities of the pending intent {@code sender}, which
     * {@code by} sent, as its creator (ADR 0097, ADR 0104).
     */
    int startPendingIntent(IntentSenders.Sender sender, Intent[] intents, String resolvedType,
            IntentSenders.Caller by) {
        ActivityRecord over = by.answer != null ? topOf(by.uid) : null;
        if (by.answer != null && (over == null || leaving(over))) {
            // No activity of the app to open it on, or one the user closed.
            return ActivityManager.START_CANCELED;
        }
        Origin origin = by.user ? Origin.USER : Origin.PENDING_INTENT;
        List<Start> all = new ArrayList<>();
        for (int i = 0; i < intents.length; i++) {
            all.add(new Start(origin, sender.uid, sender.packageName, by.uid, intents[i],
                    i == intents.length - 1 ? resolvedType : null));
        }
        all.get(0).source = over != null ? over : ownRecord(by.resultTo, by.uid);
        if (by.answer != null) {
            Start last = all.get(all.size() - 1);
            last.result = by.answer;
            last.requestCode = 0;
        } else if (by.requestCode >= 0) {
            Start last = all.get(all.size() - 1);
            last.result = all.get(0).source;
            last.resultWho = by.resultWho;
            last.requestCode = by.requestCode;
        }
        return start(all);
    }

    /** Gets the result of an activity for the system; must not wait. */
    interface SystemAnswer {
        void result(int resultCode, Intent data);
    }

    /**
     * What stands for the system where an activity's result goes (ADR 0282),
     * for {@link IntentSenders.Caller#answer}. It is in no task.
     */
    static ActivityRecord answerTo(SystemAnswer answer) {
        ActivityInfo info = new ActivityInfo();
        info.packageName = Packages.FRAMEWORK;
        info.name = "com.android.server.credentials.CredentialManagerService";
        info.applicationInfo = PlatformPackage.applicationInfo();
        ActivityRecord r = new ActivityRecord(info, new Intent(), Process.SYSTEM_UID,
                Packages.FRAMEWORK, null, null);
        r.systemAnswer = answer;
        return r;
    }

    /**
     * Finishes the activities that owe {@code answer} a result, with what
     * they opened above them. What the app or another request put there
     * stays.
     */
    void finishFor(ActivityRecord answer) {
        List<ActivityRecord> all = new ArrayList<>();
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.resultTo == answer) {
                    all.add(r);
                }
            }
        }
        for (ActivityRecord r : all) {
            finish(r, () -> {
                if (mTasks.taskOf(r) == null) {
                    return List.of();
                }
                List<ActivityRecord> task = mTasks.members(r);
                List<ActivityRecord> out = new ArrayList<>();
                boolean another = false;
                for (ActivityRecord a : task.subList(task.indexOf(r), task.size())) {
                    ActivityRecord end = a;
                    while (end != r && end.resultTo != null) {
                        end = end.resultTo;
                    }
                    another |= end.systemAnswer != null;
                    if (end == r || (!another && end == a && a.uid == r.uid
                            && a.launchedFromUid == r.uid)) {
                        out.addAll(0, alone(a).get());
                    }
                }
                return out;
            }, Activity.RESULT_CANCELED, null, null);
        }
    }

    /**
     * Starts {@code intent} for the user on behalf of the app {@code uid}
     * ({@code packageName}), as its own start would resolve and check it:
     * what a notification the system shows for the app opens (a finished
     * download, ADR 0220). Android's start result.
     */
    int startForUser(int uid, String packageName, Intent intent, String resolvedType) {
        Start s = new Start(Origin.USER, uid, packageName, uid, intent, resolvedType);
        return start(List.of(s));
    }

    /** As above for a stack of activities, the last one on top (a shortcut's). */
    int startForUser(int uid, String packageName, Intent[] intents) {
        List<Start> all = new ArrayList<>();
        for (Intent i : intents) {
            all.add(new Start(Origin.USER, uid, packageName, uid, i, null));
        }
        return start(all);
    }

    /**
     * The one entry for what the user opens from outside of Android (a link
     * in a browser): {@code intent} for the activity {@code target}, which
     * the caller chose and checked. True when its process runs; false when
     * the activity waits for sysd to start the process with it.
     */
    boolean startByUser(ActivityInfo target, Intent intent) {
        Start s = new Start(Origin.USER, Process.SHELL_UID, null, Process.SHELL_UID, intent,
                null);
        s.info = target;
        s.shown = true;
        start(List.of(s));
        ProcessRun run;
        synchronized (this) {
            AppProcess p = processOf(mPackages.process(target));
            if (p == null) {
                return false;
            }
            run = new ProcessRun(p.key, p.pid).inWindow(
                    Math.max(AppWindows.FIRST, mTasks.frontWindow(p.pid)));
            // The window it is in now, of the several an app can have.
            focus(run);
        }
        return true;
    }

    /**
     * The user opens the app {@code packageName}, at {@code activity} or
     * (null) as it is, at its launcher activity when it shows none.
     * {@code shown}: its window is in front already. False when it has no
     * such activity.
     */
    boolean openApp(String packageName, String activity, boolean shown) {
        return openApp(packageName, activity, shown, mControl.stops().now(), 0);
    }

    /**
     * As above, for what the user did at that number of the stops;
     * {@code closes}: and, when {@code shown}, of the windows they closed.
     */
    private boolean openApp(String packageName, String activity, boolean shown, long asked,
            long closes) {
        if (activity == null) {
            synchronized (this) {
                ActivityRecord front = mTasks.front(packageName);
                AppProcess p = front != null ? processOf(front.process) : null;
                if (p != null && p.pid == front.pid) {
                    // sysd brought a window of the app forward: with several,
                    // the one the user was in last is the right one.
                    if (!shown || severalWindows(packageName)) {
                        focus(front.run());
                    }
                    return true;
                }
            }
        }
        ComponentName cn = mPackages.resolve(packageName, activity);
        ActivityInfo info = cn != null ? mPackages.activityInfo(cn, 0) : null;
        if (info == null) {
            return false;
        }
        Start s = openStart(info, activity == null);
        s.shown = shown;
        s.running = shown;
        s.asked = asked;
        s.closes = closes;
        start(List.of(s));
        return true;
    }

    /**
     * The user's start of {@code info}; {@code launcher}: opened by
     * package, with the intent getLaunchIntentForPackage makes (MAIN with
     * the INFO or LAUNCHER category the activity was picked by).
     */
    private Start openStart(ActivityInfo info, boolean launcher) {
        String category = launcher && mPackages != null
                ? mPackages.launchCategory(new ComponentName(info.packageName, info.name))
                : Intent.CATEGORY_LAUNCHER;
        Intent intent = new Intent(Intent.ACTION_MAIN)
                .addCategory(category)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                        | (launcher ? Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED : 0));
        Start s = new Start(Origin.USER, Process.SHELL_UID, null, Process.SHELL_UID, intent,
                null);
        s.info = info;
        return s;
    }

    /**
     * sysd: the user started {@code packageName}, which runs, at
     * {@code activity} or (null) as it is. sysd brought its window forward,
     * which can be gone by now: a new one is asked for then.
     */
    @Override
    public void onStartActivity(String packageName, String activity, long asked) {
        long closes;
        synchronized (this) {
            closes = mWindows.closes();
        }
        inOrder(() -> {
            if (!openApp(packageName, activity, true, asked, closes)) {
                Slog.w(TAG, "the user started " + packageName + "/" + activity
                        + ": no such activity");
            }
        });
    }

    /**
     * Runs what sysd says of the windows the user opens, off its reader (a
     * launch waits for lines it reads) and in the order it said it: what is
     * opened while a running process gets its window comes after that.
     */
    void inOrder(Runnable r) {
        mUserStarts.execute(r);
    }

    // --- the start path (docs/plan/activity-process-model.md, stage 3) ------------

    /** One start on its way: who asks for what. */
    private final class Start {
        /** The last stop before it ({@link PackageStops#now}). */
        long asked = mControl.stops().now();
        final Origin origin;
        /** Whose start it is: the calling app, or the creator of the pending intent. */
        final int uid;
        /** That app's package; null for the user. */
        final String packageName;
        /** Who asks for it now: the caller, or who sent the pending intent. */
        final int asker;
        Intent intent;
        final String type;
        /** The activity that starts it, and the one that gets a result; or null. */
        ActivityRecord source;
        ActivityRecord result;
        String resultWho;
        int requestCode = -1;
        /**
         * What it resolved to: an activity, Windows' handler of a URI, or
         * the question which one.
         */
        ActivityInfo info;
        Chooser.Target handler;
        Chooser.Question question;
        /** The user chose the activity for it. */
        boolean chosen;
        /** The chooser that hears what was chosen in Windows' share sheet; or null. */
        Chooser.Question told;
        /** The addresses the intent grants the activity, or null. */
        UriGrants.Needed grants;
        /** Its window is in front already, or comes there with its process. */
        boolean shown;
        /**
         * sysd found its process running and does no more for it: when that
         * has no window any more, only this asks for one.
         */
        boolean running;
        /** The last window the user closed before it, when {@link #running}. */
        long closes;
        /**
         * Of an app the user does not see, into a task of its own: nothing
         * comes to the front for it.
         */
        boolean unseen;

        Start(Origin origin, int uid, String packageName, int asker, Intent intent, String type) {
            this.origin = origin;
            this.uid = uid;
            this.packageName = packageName;
            this.asker = asker;
            this.intent = intent;
            this.type = type;
        }
    }

    /**
     * Does the starts {@code all}, each started by the activity before it:
     * resolve, check, pick the tasks ({@link ActivityStarts}), show. All of
     * them or none. Returns ActivityManager's code for the last one.
     */
    private int start(List<Start> all) {
        Start last = all.get(all.size() - 1);
        if (mControl.stops().fromStopped(Binder.getCallingPid())) {
            return ActivityManager.START_ABORTED;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            if (mInstallRequests != null && all.size() == 1 && last.packageName != null
                    && InstallRequests.kind(last.intent, last.type) != InstallRules.NONE) {
                return startInstallRequest(last);
            }
            if (all.size() == 1 && last.packageName != null && AccountPicker.matches(last.intent,
                    mPackages != null
                            && mPackages.uid(AccountManagerService.MICROG) >= 0)) {
                return chooseAccount(last);
            }
            if (all.size() == 1 && last.packageName != null && mMediaRequests != null
                    && MediaRequests.matches(last.intent)) {
                return mediaRequest(last);
            }
            if (all.size() == 1 && last.uid == android.os.Process.SYSTEM_UID
                    && PrintManagerService.asks(last.intent)) {
                return print(last);
            }
            if (all.size() == 1 && home(last)) {
                return toHome(last);
            }
            for (Start s : all) {
                int r = s.info != null || s.handler != null ? ActivityManager.START_SUCCESS
                        : resolve(s);
                if (r == ActivityManager.START_SUCCESS && s.info == null && all.size() > 1) {
                    r = ActivityManager.START_INTENT_NOT_RESOLVED;
                }
                if (r == ActivityManager.START_INTENT_NOT_RESOLVED) {
                    Missing.count(s.uid, NAME + ".startActivity");
                    Slog.w(TAG, "startActivity " + Links.describe(s.intent) + " from " + s.packageName
                            + ": no activity");
                }
                if (r != ActivityManager.START_SUCCESS) {
                    cancelResult(last);
                    return r;
                }
            }
            if (!last.chosen && !allowed(last)) {
                // Android blocks these the same way: no exception, nothing
                // started.
                Slog.w(TAG, "startActivity " + Links.describe(last.intent) + " from "
                        + last.packageName
                        + " in the background: not started");
                cancelResult(last);
                return ActivityManager.START_ABORTED;
            }
            if (last.question != null) {
                return ask(last);
            }
            if (last.handler != null && last.handler.share()) {
                return share(last);
            }
            if (last.handler != null && last.handler.camera()) {
                return takePicture(last);
            }
            if (last.handler != null && last.handler.picker()) {
                return pick(last);
            }
            if (last.handler != null) {
                return handOff(last);
            }
            for (Start s : all) {
                if (!grant(s)) {
                    cancelResult(last);
                    return ActivityManager.START_PERMISSION_DENIED;
                }
            }
            return place(all);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Finds the activity (or Windows' handler) that {@code s} starts and
     * checks that its app may start it. An implicit intent goes to what
     * handles it ({@link Chooser}); with several, and for
     * {@code ACTION_CHOOSER}, {@code s} gets the question for the user.
     */
    private int resolve(Start s) {
        ComponentName cn = s.intent != null ? s.intent.getComponent() : null;
        if (s.intent == null || mPackages == null) {
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        boolean chooser = s.packageName != null && Chooser.matches(s.intent);
        if (!chooser && cn != null && !Chooser.windows(cn) && !Chooser.ours(cn)) {
            s.info = mPackages.resolveActivity(cn.getPackageName(), s.intent);
        } else {
            Intent intent = Chooser.implicit(s.intent);
            Chooser.Question q = chooser
                    ? Chooser.of(mPackages, s.packageName, s.uid, s.intent)
                    : Chooser.which(Chooser.targets(mPackages, s.packageName, s.uid, intent,
                            s.type, true, false), intent, s.type);
            boolean single = q.targets.size() == 1
                    && (!chooser || Chooser.launchesSingle(s.intent));
            if (!single && (chooser || s.packageName != null && !q.targets.isEmpty())) {
                s.question = q;
                return ActivityManager.START_SUCCESS;
            }
            if (!single) {
                return ActivityManager.START_INTENT_NOT_RESOLVED;
            }
            Chooser.Target t = q.targets.get(0);
            s.intent = t.intent;
            s.info = t.app;
            if (chooser && t.share()) {
                s.told = q;
            } else if (chooser) {
                Chooser.tell(q, t, s.uid);
            }
            if (t.app == null) {
                s.handler = t;
                return ActivityManager.START_SUCCESS;
            }
        }
        ActivityInfo a = s.info;
        if (a == null) {
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        String denied = Chooser.denied(a, s.uid);
        if (denied != null) {
            denied = "Permission Denial: starting " + Links.describe(s.intent) + " from "
                    + s.packageName
                    + " (uid " + s.uid + "): " + denied;
            if (s.origin == Origin.APP) {
                cancelResult(s);
                throw new SecurityException(denied);
            }
            Slog.w(TAG, denied);
            return ActivityManager.START_PERMISSION_DENIED;
        }
        return ActivityManager.START_SUCCESS;
    }

    /**
     * Finds the addresses the intent of {@code s} grants its activity (ADR
     * 0196): of the app whose start it is, for a pending intent its
     * creator. When that app may not give one, a SecurityException to a
     * calling app, else false. Not with the lock held: sysd may be asked.
     */
    private boolean grant(Start s) {
        try {
            s.grants = mUriGrants.needed(s.uid, s.info.packageName, s.intent);
            return true;
        } catch (SecurityException e) {
            if (s.origin == Origin.APP) {
                throw e;
            }
            Slog.w(TAG, "start of " + s.info.packageName + "/" + s.info.name + " by "
                    + s.packageName + ": it may not grant an address of the intent");
            return false;
        }
    }

    /** {@link #seen}, for a question about the app {@code uid}. */
    synchronized boolean userSees(int uid) {
        return seen(uid);
    }

    /** Whether {@code s} may start anything now ({@link ActivityStarts#allowed}). */
    private synchronized boolean allowed(Start s) {
        boolean own = s.info != null && s.info.applicationInfo != null
                && s.info.applicationInfo.uid == s.uid;
        ActivityRecord front = own ? mTasks.front(s.info.packageName) : null;
        return ActivityStarts.allowed(s.origin, seen(s.asker), seen(s.uid),
                front != null && processOf(front.process) != null);
    }

    /**
     * Whether the user sees the app {@code uid}, or did until a moment ago:
     * an activity of it is visible in a window that is not minimized, or
     * one was started, finished or went with its process in the last
     * {@link #SEEN_MS}.
     */
    private boolean seen(int uid) {
        Long at = mSeen.get(uid);
        return visible(uid) || (at != null && SystemClock.uptimeMillis() - at < SEEN_MS);
    }

    /** Whether an activity of the app {@code uid} is visible in a window; lock held. */
    private boolean visible(int uid) {
        for (ActivityRecord r : mActivities.values()) {
            // Not one whose window is gone and that still finishes.
            int state = r.uid == uid && mWindows.has(r.pid, r.window) ? processStateOf(r) : -1;
            if (state >= 0 && state <= ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND
                    && mControl.windowState(r.run())
                            != Lifecycle.Window.MINIMIZED) {
                return true;
            }
        }
        return false;
    }

    /** Whether a window of {@code packageName} has Windows' focus. */
    boolean inFront(String packageName) {
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.app != null && r.life.alive() && mWindows.usable(r.pid, r.window)
                        && r.component.getPackageName().equals(packageName)
                        && mControl.windowState(r.run()) == Lifecycle.Window.FOCUSED) {
                    return true;
                }
            }
            return false;
        }
    }

    /** The user just used the app {@code uid} (a click on its notification). */
    synchronized void touched(int uid) {
        mSeen.put(uid, SystemClock.uptimeMillis());
    }

    /** Puts the resolved activities {@code all} in their tasks and shows the last one. */
    private int place(List<Start> all) {
        Set<ActivityRecord> changed = new HashSet<>();
        int code = ActivityManager.START_SUCCESS;
        for (Start s : all) {
            packageStopped(s.info.packageName);
        }
        synchronized (this) {
            for (Start s : all) {
                if (mControl.stops().since(s.info.packageName, s.asked)) {
                    // Its app was stopped meanwhile.
                    cancelResult(all.get(all.size() - 1));
                    return ActivityManager.START_ABORTED;
                }
                ProcessKey key = mPackages.process(s.info);
                if (s.running && processOf(key) == null
                        && mWindows.closedSince(key, s.closes)) {
                    // The user closed the window that came forward for it,
                    // and no other one is left: that is what they want now.
                    return ActivityManager.START_ABORTED;
                }
            }
            ActivityRecord before = null;
            for (Start s : all) {
                if (before != null) {
                    s.source = before;
                }
                int flags = s.intent.getFlags();
                if ((flags & Intent.FLAG_ACTIVITY_FORWARD_RESULT) != 0 && s.source != null) {
                    if (s.requestCode >= 0) {
                        cancelResult(s);
                        return ActivityManager.START_FORWARD_AND_REQUEST_CONFLICT;
                    }
                    s.result = s.source.resultTo;
                    s.resultWho = s.source.resultWho;
                    s.requestCode = s.source.requestCode;
                    s.source.resultTo = null;
                }
                changed.addAll(s.source != null ? mTasks.members(s.source) : List.of());
                ActivityStarts.Outcome<ActivityRecord> out = place(s, changed);
                before = out.activity;
                changed.addAll(mTasks.members(before));
                code = out.result == ActivityStarts.Result.STARTED ? ActivityManager.START_SUCCESS
                        : out.result == ActivityStarts.Result.TASK_TO_FRONT
                                ? ActivityManager.START_TASK_TO_FRONT
                                : ActivityManager.START_DELIVERED_TO_TOP;
            }
            show(all.get(all.size() - 1), before);
        }
        reconcile(changed);
        return code;
    }

    /** One of {@link #place(List)}; with the lock held. */
    private ActivityStarts.Outcome<ActivityRecord> place(Start s, Set<ActivityRecord> changed) {
        ActivityInfo info = s.info;
        String packageName = info.packageName;
        Intent intent = new Intent(s.intent)
                .setComponent(new ComponentName(packageName, info.name));
        if (s.source == null) {
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        }
        ProcessKey key = mPackages.process(info);
        AppProcess p = processOf(key);
        s.unseen = s.origin != Origin.USER && !seen(s.asker) && !seen(s.uid);
        Tasks.Spec spec = new Tasks.Spec(packageName, packageName + "/"
                + (info.targetActivity != null ? info.targetActivity : info.name),
                info.taskAffinity, info.launchMode, new Intent.FilterComparison(intent),
                s.origin == Origin.USER && intent.hasCategory(Intent.CATEGORY_LAUNCHER));
        ActivityStarts.Outcome<ActivityRecord> out = mStarts.start(
                new ActivityStarts.Request<>(spec, intent.getFlags(), info.documentLaunchMode,
                        intent.getData(), s.source, s.result,
                        p != null ? p.pid : Tasks.NO_PROCESS),
                () -> new ActivityRecord(info, intent, s.uid, s.packageName, key, p));
        boolean created = out.result == ActivityStarts.Result.STARTED;
        ActivityRecord r = out.activity;
        r.asked = Math.max(r.asked, s.asked);
        if (created) {
            mActivities.put(r.token, r);
            mClosedApps.closed(r.component.getPackageName(), false);
            if (p != null) {
                giveWindow(r, s.source, !s.unseen);
            }
            if (!out.resultCanceled) {
                r.resultTo = s.result;
                r.resultWho = s.resultWho;
                r.requestCode = s.requestCode;
            }
        } else if (out.newIntent) {
            r.newIntents.add(new ReferrerIntent(intent, s.packageName));
        }
        if (s.grants != null && (created || out.newIntent)) {
            // Given when the activity gets the intent.
            r.grants.add(s.grants);
        }
        if (s.result != null && (out.resultCanceled || !created)) {
            addResult(s.result, s.resultWho, s.requestCode, Activity.RESULT_CANCELED, null,
                    null, changed);
        }
        finishAll(out.finished, changed);
        mSeen.put(r.uid, SystemClock.uptimeMillis());
        Slog.i(TAG, "start of " + r.component.flattenToShortString() + " by "
                + (s.packageName != null ? s.packageName : "the user") + ": "
                + out.result.name().toLowerCase(java.util.Locale.ROOT)
                + (out.newIntent ? ", new intent" : "") + " in task " + mTasks.idOf(r));
        return out;
    }

    /**
     * Makes {@code r}, which {@code s} started, visible: its process starts
     * when there is none with a window, and its window comes forward when
     * another app or the user asked for it. With the lock held.
     */
    private void show(Start s, ActivityRecord r) {
        ProcessKey key = r.process;
        if (r.app == null) {
            List<ActivityRecord> waiting = new ArrayList<>();
            for (ActivityRecord a : mActivities.values()) {
                if (a.app == null && a.process.equals(key)) {
                    waiting.add(a);
                }
            }
            request(r, waiting, !s.shown || s.running, s.asked);
        } else if (severalWindows(r.component.getPackageName())
                ? !s.unseen && !(s.source != null && s.source.run().equals(r.run()))
                : !s.shown && (s.origin == Origin.USER || r.uid != s.asker
                        || (s.source != null && s.source.pid != r.pid))) {
            // For the user, or in another window than what started it. Of
            // several windows, the one that came forward may be another one.
            focus(r.run());
        }
    }

    /**
     * {@code waiting} waits for its process, {@code r} the first of them:
     * sysd starts it when {@code ask}. With the lock held.
     */
    private void request(ActivityRecord r, List<ActivityRecord> waiting, boolean ask,
            long asked) {
        ProcessKey key = r.process;
        mRequested.computeIfAbsent(key, k -> new HashSet<>()).add(r.component.getClassName());
        if (ask) {
            Control.reply("start " + key.packageName + " " + key.processName + " "
                    + r.component.getClassName() + " " + asked);
        }
        long request = ++mRequests;
        waiting.forEach(a -> a.request = request);
        mTimer.schedule(() -> {
            synchronized (this) {
                // Not what waits for a later process.
                waiting.removeIf(a -> a.request != request);
            }
            notStarted(key, waiting);
        }, PROCESS_WAIT_MS, TimeUnit.MILLISECONDS);
    }

    /**
     * Gives {@code r}, whose process is there, the window it shows in; a new
     * one is asked for, and {@code r} waits for it. {@code source}: what
     * started it, or null. {@code mayOpen}: a new window may come up. With
     * the lock held.
     */
    private void giveWindow(ActivityRecord r, ActivityRecord source, boolean mayOpen) {
        String packageName = r.component.getPackageName();
        int pid = r.pid;
        // Not in any yet: what is asked below is about the others.
        mTasks.moveToWindow(r, AppWindows.NONE);
        AppWindows.Choice c = mWindows.choose(pid,
                mTasks.windowOfTask(r, pid, w -> mWindows.usable(pid, w)),
                mayOpen && mSeveral.contains(packageName), r.opaque,
                source != null && source.pid == pid ? source.window : AppWindows.NONE,
                mTasks.frontWindow(pid),
                w -> mTasks.running(packageName, pid, w));
        r.window = c.window;
        mTasks.moveToWindow(r, c.window);
        if (c.open) {
            ProcessRun run = r.run();
            Slog.i(TAG, r.component.flattenToShortString() + " gets window " + c.window
                    + " of pid " + pid);
            Control.reply("open-window " + run.words());
            mTimer.schedule(() -> windowRefused(run, "timeout"), WINDOW_WAIT_MS,
                    TimeUnit.MILLISECONDS);
        }
    }

    /** Whether tasks of {@code packageName} get windows of their own from now on. */
    synchronized void setSeveralWindows(String packageName, boolean several) {
        if (several) {
            mSeveral.add(packageName);
        } else {
            mSeveral.remove(packageName);
        }
    }

    /**
     * The further window {@code run} does not come: what waits for it shows
     * in another window of the process, or finishes when there is none.
     */
    void windowRefused(ProcessRun run, String reason) {
        Set<ActivityRecord> changed = new HashSet<>();
        synchronized (this) {
            if (!mWindows.opening(run.pid, run.window)) {
                return;
            }
            mWindows.giveUp(run.pid, run.window);
            Slog.w(TAG, "no window " + run + " (" + reason + ")");
            if (!mWindows.any(run.pid)) {
                emptied(run);
            }
            // One that comes late closes again.
            Control.reply("task-empty " + run.words());
            List<ActivityRecord> waiting = new ArrayList<>();
            for (ActivityRecord r : mTasks.frontFirst()) {
                if (r.pid == run.pid && r.window == run.window) {
                    waiting.add(r);
                }
            }
            int other = mWindows.shared(run.pid, AppWindows.NONE,
                    mTasks.frontWindow(run.pid));
            List<ActivityRecord> late = new ArrayList<>();
            for (ActivityRecord r : waiting) {
                changed.addAll(mTasks.members(r));
                if (other != AppWindows.NONE) {
                    r.window = other;
                    r.prepareUntil = 0;
                    mTasks.moveToWindow(r, other);
                } else if (r.life.alive()) {
                    mTasks.finish(r);
                    late.add(r);
                }
            }
            finishAll(late, changed);
            if (other != AppWindows.NONE && !waiting.isEmpty()) {
                // Those below the task that comes into their window stop.
                changed.addAll(mTasks.stack(run.key.packageName, run.pid, other));
                focus(waiting.get(0).run());
            }
        }
        reconcile(changed);
    }

    /** The window of the activity {@code token}, or null; for its windows. */
    synchronized ProcessRun windowOf(IBinder token) {
        ActivityRecord r = mActivities.get(token);
        return r != null && r.pid != Tasks.NO_PROCESS && r.window != AppWindows.NONE
                ? r.run() : null;
    }

    /** The place of an activity among those of its window; null for another token. */
    synchronized ActivityOrder<IBinder> orderOf(IBinder token) {
        ActivityRecord r = mActivities.get(token);
        if (r == null) {
            return null;
        }
        java.util.Set<IBinder> below = new java.util.HashSet<>();
        java.util.Set<IBinder> above = new java.util.HashSet<>();
        boolean overAnother = false;
        boolean passed = false;
        for (ActivityRecord a : mTasks.stack(r.component.getPackageName(), r.pid, r.window)) {
            if (a == r) {
                passed = true;
            } else if (passed) {
                above.add(a.token);
            } else {
                below.add(a.token);
                overAnother |= a.life.alive();
            }
        }
        return new ActivityOrder<>(overAnother, below, above);
    }

    private void focus(ProcessRun run) {
        // One that opens comes to the front by itself.
        if (!mWindows.opening(run.pid, run.window)
                && mControl.windowState(run) != Lifecycle.Window.FOCUSED) {
            Control.reply("focus " + run.words());
        }
    }

    /**
     * What a stop of {@code packageName} ends: the activities of its
     * processes and those from before it that wait for one. Nothing when it
     * was not stopped, or that is done.
     */
    void packageStopped(String packageName) {
        java.util.Map<ProcessKey, List<ActivityRecord>> waiting = new java.util.HashMap<>();
        List<Integer> ended = new ArrayList<>();
        synchronized (this) {
            for (AppProcess p : mProcesses.of(packageName)) {
                if (mControl.stops().fromStopped(p.pid)) {
                    ended.add(p.pid);
                }
            }
            for (ActivityRecord r : mActivities.values()) {
                if (r.app == null && r.process.packageName.equals(packageName)
                        && mControl.stops().since(packageName, r.asked)) {
                    waiting.computeIfAbsent(r.process, k -> new ArrayList<>()).add(r);
                }
            }
        }
        ended.forEach(this::processDied);
        waiting.forEach(this::notStarted);
    }

    /** The process {@code key} that was asked for does not come. */
    void startFailed(ProcessKey key) {
        List<ActivityRecord> waiting = new ArrayList<>();
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.app == null && r.process.equals(key)) {
                    waiting.add(r);
                }
            }
        }
        notStarted(key, waiting);
    }

    /** The process for {@code waiting} did not come: the callers get RESULT_CANCELED. */
    private void notStarted(ProcessKey key, List<ActivityRecord> waiting) {
        Set<ActivityRecord> changed = new HashSet<>();
        synchronized (this) {
            List<ActivityRecord> late = new ArrayList<>();
            for (ActivityRecord r : waiting) {
                if (r.app == null && r.life.alive()) {
                    changed.addAll(mTasks.members(r));
                    mTasks.finish(r);
                    late.add(r);
                }
            }
            if (late.isEmpty()) {
                return;
            }
            Slog.w(TAG, "the process " + key.processName + " did not start");
            boolean others = false;
            for (ActivityRecord r : mActivities.values()) {
                others |= r.app == null && r.process.equals(key) && !late.contains(r);
            }
            if (!others) {
                mRequested.remove(key);
            }
            finishAll(late, changed);
        }
        reconcile(changed);
    }

    /**
     * sysd started the process {@code p} with a window, for {@code named}:
     * the activities that wait for it are launched. When no start of an app
     * asked for {@code named}, the user did ({@code launcher}: without
     * naming an activity); one that runs in another process is started
     * there, and this window closes.
     */
    void attached(ProcessRecord p, ActivityInfo named, boolean launcher) {
        ProcessKey key = p.key;
        String packageName = p.packageName;
        int pid = p.pid;
        boolean requested;
        boolean empty;
        synchronized (this) {
            if (mControl.stops().fromStopped(pid)) {
                // It ends: what is asked for since waits for the next one.
                return;
            }
            mExitWords.remove(pid);
            mProcesses.put(new AppProcess(p));
            mWindows.first(pid);
            Set<String> asked = mRequested.remove(key);
            requested = !launcher && asked != null && asked.contains(named.name);
            // The front task gets the window that came with the process.
            for (ActivityRecord r : mTasks.frontFirst()) {
                if (r.app == null && r.process.equals(key)) {
                    give(r, p.thread, pid);
                }
            }
            empty = mTasks.stack(packageName, pid, AppWindows.FIRST).isEmpty();
        }
        ProcessRun first = new ProcessRun(key, pid);
        if (!requested) {
            Start s = openStart(named, launcher);
            if (mControl.stops().fromStopped(pid)) {
                return;
            }
            s.shown = mPackages.process(named).equals(key);
            start(List.of(s));
            if (!s.shown) {
                closeIfEmpty(first, false);
            }
        } else if (empty) {
            // Who asked for it finished meanwhile.
            closeIfEmpty(first, false);
        } else {
            reconcile(packageName);
        }
    }

    /** {@code r}, which waited for its process, gets it and a window there; lock held. */
    private void give(ActivityRecord r, IApplicationThread app, int pid) {
        r.app = app;
        r.pid = pid;
        mTasks.attached(r, pid);
        giveWindow(r, null, true);
    }

    /** Whether activities of {@code packageName} are in more than one window; lock held. */
    private boolean severalWindows(String packageName) {
        ProcessRun one = null;
        for (ActivityRecord r : mActivities.values()) {
            if (r.app != null && r.life.alive()
                    && r.component.getPackageName().equals(packageName)) {
                if (one != null && !one.equals(r.run())) {
                    return true;
                }
                one = r.run();
            }
        }
        return false;
    }

    /** The process {@code key} if it can show activities, or null; lock held. */
    private AppProcess processOf(ProcessKey key) {
        AppProcess p = mProcesses.get(key);
        return p != null && mWindows.usable(p.pid) && !mControl.stops().fromStopped(p.pid)
                ? p : null;
    }

    /**
     * Lets the user choose what takes the start {@code s} (ADR 0187). Its
     * activity is paused meanwhile, as below Android's chooser; without a
     * choice the result it asked for is RESULT_CANCELED.
     */
    private int ask(Start s) {
        ActivityRecord source = s.source;
        if (source != null && !hold(source)) {
            return ActivityManager.START_CANCELED;
        }
        Chooser.ask(asker(s), s.question, target -> {
            try {
                if (target == null) {
                    cancelResult(s);
                } else {
                    startChosen(s, target);
                }
            } finally {
                if (source != null) {
                    release(source);
                }
            }
        });
        return ActivityManager.START_SUCCESS;
    }

    /** Starts what the user chose for {@code s}, as the app that asked. */
    private void startChosen(Start s, Chooser.Target target) {
        Start n = new Start(s.origin, s.uid, s.packageName, s.asker, target.intent,
                target.intent.getType());
        n.source = s.source;
        n.result = s.result;
        n.resultWho = s.resultWho;
        n.requestCode = s.requestCode;
        n.info = target.app;
        n.handler = target.app == null ? target : null;
        n.chosen = true;
        n.told = s.question;
        String denied = target.app != null ? Chooser.denied(target.app, s.uid) : null;
        if (denied != null) {
            // It held the permission when the question came up.
            Slog.w(TAG, "what was chosen for " + s.packageName + " is not started: " + denied);
            cancelResult(n);
            return;
        }
        try {
            start(List.of(n));
        } catch (RuntimeException e) {
            // An address of the intent that the app may not grant: it asked
            // long ago, and nobody is left to throw at.
            Slog.w(TAG, "start of what was chosen for " + s.packageName + ": " + e.getMessage());
            cancelResult(n);
        }
    }

    /**
     * An install or uninstall the app of {@code s} asks for (ADR 0211): the
     * confirmation opens in front of its activity, which pauses meanwhile.
     */
    private int startInstallRequest(Start s) {
        if (!allowed(s)) {
            Slog.w(TAG, "startActivity " + Links.describe(s.intent) + " from " + s.packageName
                    + " in the background: not started");
            cancelResult(s);
            return ActivityManager.START_ABORTED;
        }
        ActivityRecord page = s.source != null && s.source.uid == s.uid ? s.source
                : topOf(s.uid);
        return mInstallRequests.start(s.uid, s.packageName, s.intent, s.type, page, s.result,
                s.resultWho, s.requestCode);
    }

    /**
     * {@code FLAG_ACTIVITY_FORWARD_RESULT} of a start that a dialog
     * answers: the result goes to whom its source answers to. False when it
     * asks for a result too.
     */
    private boolean forwardResult(Start s) {
        if ((s.intent.getFlags() & Intent.FLAG_ACTIVITY_FORWARD_RESULT) == 0 || s.source == null) {
            return true;
        }
        synchronized (this) {
            if (s.requestCode >= 0) {
                cancelResult(s);
                return false;
            }
            s.result = s.source.resultTo;
            s.resultWho = s.source.resultWho;
            s.requestCode = s.source.requestCode;
            s.source.resultTo = null;
        }
        return true;
    }

    /**
     * The app that gets the answer of {@code s}: its result's, which is not
     * the one that starts it when that is a pending intent of another app.
     */
    private static BrokerCodec.Caller answered(Start s) {
        return s.result != null
                ? new BrokerCodec.Caller(s.result.uid, s.result.component.getPackageName(),
                        s.result.pid)
                : asker(s);
    }

    /**
     * The app whose start {@code s} is, with the process of the activity
     * that starts it when that is one of the app.
     */
    private static BrokerCodec.Caller asker(Start s) {
        boolean own = s.source != null && s.source.uid == s.uid;
        return new BrokerCodec.Caller(s.uid, s.packageName, own ? s.source.pid : 0);
    }

    /**
     * Lets the user choose an account for the app of {@code s} (ADR 0238),
     * in front of its activity, which pauses meanwhile. The app that gets
     * the answer is the one the user is asked about: another one than the
     * starter's when an activity passes its caller's request on, or a
     * pending intent of another app was sent.
     */
    private int chooseAccount(Start s) {
        return askUser(s, answer -> AccountPicker.ask(answered(s), s.intent, data ->
                answer.accept(data != null ? Activity.RESULT_OK : Activity.RESULT_CANCELED,
                        data)));
    }

    /**
     * Asks the user about other apps' media for the app whose request it is
     * (ADR 0255): a pending intent's is its creator's, whoever sends it.
     */
    private int mediaRequest(Start s) {
        return askUser(s, answer -> mMediaRequests.ask(
                asker(s), s.intent, yes ->
                        answer.accept(yes ? Activity.RESULT_OK : Activity.RESULT_CANCELED,
                                null)));
    }

    /**
     * Has {@code ask} ask the user in front of the activity of {@code s},
     * which pauses meanwhile; the answer is the activity's result.
     */
    private int askUser(Start s,
            java.util.function.Consumer<java.util.function.BiConsumer<Integer, Intent>> ask) {
        if (!allowed(s)) {
            Slog.w(TAG, "startActivity " + Links.describe(s.intent) + " from " + s.packageName
                    + " in the background: not started");
            cancelResult(s);
            return ActivityManager.START_ABORTED;
        }
        if (!forwardResult(s)) {
            return ActivityManager.START_FORWARD_AND_REQUEST_CONFLICT;
        }
        ActivityRecord top = s.source != null ? s.source : topOf(s.uid);
        // One that finishes meanwhile is not waited for.
        ActivityRecord page = top != null && hold(top) ? top : null;
        ask.accept((code, data) -> {
            try {
                if (s.result != null) {
                    deliverResult(s.result, s.resultWho, s.requestCode, code, data);
                }
            } finally {
                if (page != null) {
                    release(page);
                }
            }
        });
        return ActivityManager.START_SUCCESS;
    }

    /**
     * Opens Windows' share sheet with what {@code s} shares (ADR 0229), in
     * front of its activity, which pauses meanwhile. The chooser's app
     * hears of it only when something was chosen there. A result the caller
     * asked for is RESULT_CANCELED at the end, as of an app the chooser
     * starts in a task of its own.
     */
    private int share(Start s) {
        WindowsShare sheet = mWindowsShare;
        if (sheet == null) {
            cancelResult(s);
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        try {
            sheet.check(s.uid, s.intent);
        } catch (SecurityException e) {
            if (s.origin == Origin.APP && !s.chosen) {
                cancelResult(s);
                throw e;
            }
            Slog.w(TAG, "share of " + s.packageName + ": " + e.getMessage());
            cancelResult(s);
            return ActivityManager.START_PERMISSION_DENIED;
        }
        ActivityRecord source = s.source != null && hold(s.source) ? s.source : null;
        Thread t = new Thread(() -> {
            try {
                boolean shared = sheet.share(asker(s),
                        s.intent);
                Slog.i(TAG, "share of " + s.packageName + " with Windows: "
                        + (shared ? "shared" : "closed"));
                if (shared && s.told != null) {
                    Chooser.tell(s.told, s.handler, s.uid);
                }
            } catch (java.io.IOException | RuntimeException e) {
                Slog.w(TAG, "share of " + s.packageName + " with Windows failed: "
                        + e.getMessage());
            } finally {
                cancelResult(s);
                if (source != null) {
                    release(source);
                }
            }
        }, "andruna-share-" + s.packageName);
        t.setDaemon(true);
        t.start();
        return ActivityManager.START_SUCCESS;
    }

    /**
     * The file dialog the user chose for {@code s} beside the camera. Its
     * answer needs an activity, as {@link Pickers} says.
     */
    private int pick(Start s) {
        if (!forwardResult(s)) {
            return ActivityManager.START_FORWARD_AND_REQUEST_CONFLICT;
        }
        if (mPickers == null || s.result == null) {
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        return mPickers.start(answered(s), s.intent, s.type,
                s.result, s.resultWho, s.requestCode);
    }

    /**
     * Opens the camera window for the app of {@code s} (ADR 0240), in front
     * of its activity, which pauses meanwhile.
     */
    private int takePicture(Start s) {
        PictureCapture capture = mPictureCapture;
        if (capture == null) {
            cancelResult(s);
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        if (!forwardResult(s)) {
            return ActivityManager.START_FORWARD_AND_REQUEST_CONFLICT;
        }
        boolean thrown = s.origin == Origin.APP && !s.chosen;
        try {
            String denied = capture.denied(s.uid, s.packageName, s.intent);
            if (denied != null) {
                // Android answers the result and throws.
                if (thrown) {
                    cancelResult(s);
                }
                throw new SecurityException(denied);
            }
            capture.checkOutput(s.uid, s.intent);
        } catch (RuntimeException e) {
            // Also extras that cannot be read.
            if (thrown) {
                throw e;
            }
            cancelResult(s);
            Slog.w(TAG, "picture for " + s.packageName + ": " + e.getMessage());
            return ActivityManager.START_PERMISSION_DENIED;
        }
        ActivityRecord page = s.source != null && hold(s.source) ? s.source : null;
        capture.start(asker(s), s.intent, a -> {
            try {
                if (s.result != null) {
                    deliverResult(s.result, s.resultWho, s.requestCode,
                            a.taken ? Activity.RESULT_OK : Activity.RESULT_CANCELED, a.data);
                }
            } finally {
                if (page != null) {
                    release(page);
                }
            }
        });
        return ActivityManager.START_SUCCESS;
    }

    /**
     * Opens Windows' print dialog for the app that sends the print
     * manager's pending intent (ADR 0242), in front of its activity, which
     * pauses until the document is written.
     */
    private int print(Start s) {
        PrintManagerService printing = mPrinting;
        PrintManagerService.Job job = printing != null ? printing.claim(s.intent, s.asker) : null;
        // The print manager takes only an activity's request.
        // Windows' dialog comes to the front: only for an app the user sees.
        if (job == null || s.source == null || !seen(s.asker) || !hold(s.source)) {
            if (job != null) {
                printing.notStarted(job);
            }
            cancelResult(s);
            return ActivityManager.START_CANCELED;
        }
        ActivityRecord page = s.source;
        printing.start(job, () -> release(page));
        return ActivityManager.START_SUCCESS;
    }

    /**
     * Hands a URI intent to Windows' handler (ADR 0160). It opens outside
     * of the task, so a result the caller asked for is RESULT_CANCELED at
     * once, as Android answers a start into a new task.
     */
    private int handOff(Start s) {
        if (mPermissionRequests != null && PermissionRequests.matchesAccess(s.intent)) {
            // The page opens for the app whose start it is, not for who
            // sent its pending intent.
            ActivityRecord page = s.source != null && s.source.uid == s.uid ? s.source
                    : topOf(s.uid);
            int r = mPermissionRequests.startAccess(s.intent, page, s.result, s.resultWho,
                    s.requestCode);
            if (r != ActivityManager.START_SUCCESS) {
                cancelResult(s);
            }
            return r;
        }
        BrokerCodec.Caller caller = asker(s);
        if (UriHandoff.addAccount(this, s.handler.uri, caller, s.source, s.result,
                s.resultWho, s.requestCode)) {
            return ActivityManager.START_SUCCESS;
        }
        String what = "startActivity " + s.intent.getAction() + " from " + s.packageName;
        // From before the handler opens: it may take the focus before sysd
        // answers.
        Lifecycle.Handoff handoff = new Lifecycle.Handoff();
        if (s.source != null) {
            synchronized (this) {
                s.source.handoff = handoff;
            }
        }
        int r = ActivityManager.START_SUCCESS;
        try {
            UriHandoff.open(caller, s.handler.uri);
            Slog.i(TAG, what + ": " + android.net.Uri.parse(s.handler.uri).getScheme()
                    + " handed to " + s.handler.handler);
            if (s.source != null) {
                opened(s.source, handoff);
            }
        } catch (java.io.FileNotFoundException | IllegalArgumentException e) {
            Slog.w(TAG, what + ": Windows has no handler: " + e.getMessage());
            r = ActivityManager.START_INTENT_NOT_RESOLVED;
        } catch (SecurityException e) {
            Slog.w(TAG, what + ": " + e.getMessage());
            r = ActivityManager.START_ABORTED;
        } catch (java.io.IOException | RuntimeException e) {
            Slog.w(TAG, what + ": sysd did not open it: " + e.getMessage());
            r = ActivityManager.START_ABORTED;
        }
        cancelResult(s);
        return r;
    }

    /** Windows' handler opened for {@code source}, which pauses meanwhile. */
    private void opened(ActivityRecord source, Lifecycle.Handoff handoff) {
        synchronized (this) {
            handoff.opened();
        }
        reconcile(source);
        mTimer.schedule(() -> {
            synchronized (this) {
                handoff.limit();
            }
            reconcile(source);
        }, Lifecycle.Handoff.LIMIT_MS, TimeUnit.MILLISECONDS);
    }

    /**
     * Whether {@code s} asks for the home screen (ADR 0233) as the system's
     * is asked for: by action and category, without a component, a selector
     * or the package of an installed app.
     */
    private boolean home(Start s) {
        Intent i = s.intent;
        if (i == null) {
            return false;
        }
        String pkg = i.getPackage();
        boolean other = i.getComponent() != null || i.getSelector() != null
                || i.getData() != null || i.getType() != null || s.type != null
                || (pkg != null && mPackages != null && mPackages.uid(pkg) >= 0);
        return ActivityStarts.home(i.getAction(), i.getCategories(), other);
    }

    /**
     * Goes to the home screen (ADR 0233). The PC's is Windows' desktop: the
     * task of the app whose start it is moves to the back, as the launcher's
     * task covers it on a device. sysd minimizes its window, and the
     * window's state stops its activities. A result is RESULT_CANCELED at
     * once, as for a start into another task.
     */
    private int toHome(Start s) {
        cancelResult(s);
        if (!allowed(s)) {
            Slog.w(TAG, "startActivity home from " + s.packageName + " in the background:"
                    + " not started");
            return ActivityManager.START_ABORTED;
        }
        ActivityRecord r = s.source != null && s.source.uid == s.uid ? s.source : topOf(s.uid);
        if (r == null) {
            Slog.i(TAG, "startActivity home from " + s.packageName + ": it has no task to move");
            return ActivityManager.START_SUCCESS;
        }
        Slog.i(TAG, "startActivity home from " + s.packageName + ": Windows' desktop");
        toBack(r);
        return ActivityManager.START_SUCCESS;
    }

    /** The result {@code s} asked for, if any, is canceled: nothing gives one. */
    private void cancelResult(Start s) {
        if (s.result != null) {
            deliverResult(s.result, s.resultWho, s.requestCode, Activity.RESULT_CANCELED, null);
        }
    }

    /** The app {@code uid}'s own activity {@code token}, or null. */
    private synchronized ActivityRecord ownRecord(IBinder token, int uid) {
        ActivityRecord r = token != null ? mActivities.get(token) : null;
        return r != null && r.uid == uid ? r : null;
    }

    /**
     * The calling app's activity something of the system opens for:
     * {@code resultTo} when it is one of the caller's, else the one on top
     * in the caller's window, else one that is finishing.
     */
    private synchronized ActivityRecord askerOf(IApplicationThread caller, IBinder resultTo,
            int uid) {
        ActivityRecord r = ownRecord(resultTo, uid);
        if (r != null) {
            return r;
        }
        for (ActivityRecord a : mActivities.values()) {
            if (a.uid == uid && a.app != null && a.app.asBinder() == caller.asBinder()) {
                ActivityRecord top = mTasks.top(a.component.getPackageName(), a.pid,
                        Tasks.ANY_WINDOW);
                return top != null ? top : a;
            }
        }
        return null;
    }

    /** The activity on top in a window of the app {@code uid}, or null. */
    private synchronized ActivityRecord topOf(int uid) {
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            ActivityRecord front = mTasks.front(p.name);
            if (front != null) {
                return front;
            }
        }
        for (ActivityRecord a : mActivities.values()) {
            if (a.uid == uid) {
                ActivityRecord top = mTasks.top(a.component.getPackageName(), a.pid,
                        Tasks.ANY_WINDOW);
                return top != null ? top : a;
            }
        }
        return null;
    }

    /** {@link #reconcile(ProcessRun)} for the windows of {@code changed}. */
    private void reconcile(Collection<ActivityRecord> changed) {
        Set<ProcessRun> windows = new HashSet<>();
        synchronized (this) {
            for (ActivityRecord r : changed) {
                if (r.pid != Tasks.NO_PROCESS) {
                    windows.add(r.run());
                }
            }
        }
        windows.forEach(this::reconcile);
    }

    /**
     * Brings the activities in the window {@code run} to the states they
     * should have now ({@link Lifecycle}): called after every change of what
     * they follow from. Nothing for a window without activities.
     */
    private void reconcile(ProcessRun run) {
        String packageName = run.key.packageName;
        int pid = run.pid;
        int window = run.window;
        boolean gone;
        long ident = Binder.clearCallingIdentity();
        try {
            synchronized (this) {
                if (mTasks.stack(packageName, pid, window).isEmpty()) {
                    return;
                }
                long now = SystemClock.uptimeMillis();
                long next = mLifecycle.reconcile(
                        () -> mTasks.stack(packageName, pid, window),
                        mControl.windowState(run), mWindows.closing(pid, window), now);
                if (next != ActivityLife.NEVER) {
                    mTimer.schedule(() -> reconcile(run), next - now,
                            TimeUnit.MILLISECONDS);
                }
                gone = mTasks.stack(packageName, pid, window).isEmpty();
                focusInput(run);
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        mStateListener.run();
        if (gone) {
            closeIfEmpty(run, false);
        }
    }

    /** Says which activity in the window {@code run} the keys are for; with the lock held. */
    private void focusInput(ProcessRun run) {
        ActivityRecord top = null;
        for (ActivityRecord r : mTasks.stack(run.key.packageName, run.pid, run.window)) {
            if (r.life.alive()) {
                top = r;
            }
        }
        InputFocus.Ready ready = InputFocus.Ready.NO;
        if (top != null) {
            ready = switch (top.life.state()) {
                case RESUMED, PAUSING, PAUSED -> InputFocus.Ready.YES;
                case RESUMING -> InputFocus.Ready.AS_BEFORE;
                default -> InputFocus.Ready.NO;
            };
        }
        WindowSession.INPUT_FOCUS.top(run, top != null ? top.token : null, ready);
        WindowSession.placeInputs(run);
    }

    /** {@link #reconcile} for every window with activities of {@code packageName}. */
    private void reconcile(String packageName) {
        List<ActivityRecord> all = new ArrayList<>();
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.component.getPackageName().equals(packageName)) {
                    all.add(r);
                }
            }
        }
        reconcile(all);
    }

    private void reconcile(ActivityRecord r) {
        if (r.pid != Tasks.NO_PROCESS) {
            reconcile(r.run());
        }
    }

    /** What {@link Lifecycle} sends to the app process; with the lock held. */
    private final class AppSide implements Lifecycle.App<ActivityRecord> {
        @Override
        public ActivityLife life(ActivityRecord r) {
            return r.life;
        }

        @Override
        public boolean opaque(ActivityRecord r) {
            return r.opaque;
        }

        @Override
        public boolean held(ActivityRecord r) {
            return r.holds > 0 || (r.handoff != null && r.handoff.holds())
                    || mTasks.underAnotherWindow(r);
        }

        @Override
        public boolean leave(ActivityRecord r) {
            if (!r.noHistory) {
                return false;
            }
            mTasks.finish(r);
            finishAll(List.of(r), new HashSet<>());
            return true;
        }

        private boolean send(ActivityRecord r, ClientTransactionItem... items) {
            ClientTransaction t = new ClientTransaction(r.app);
            for (ClientTransactionItem i : items) {
                t.addTransactionItem(i);
            }
            try {
                r.app.scheduleTransaction(t);
                return true;
            } catch (RemoteException e) {
                // The process is gone; processDied follows.
                Slog.w(TAG, "the process of " + r.component.flattenToShortString()
                        + " is gone");
                return false;
            }
        }

        private ResumeActivityItem resumed(ActivityRecord r, boolean forward) {
            return new ResumeActivityItem(r.token, forward,
                    false /* shouldSendCompatFakeFocus */);
        }

        /** A pause the app reports, unlike that of the item's short form. */
        private PauseActivityItem paused(ActivityRecord r, boolean finishing,
                boolean userLeaving) {
            return new PauseActivityItem(r.token, finishing, userLeaving,
                    false /* dontReport */, false /* autoEnteringPip */);
        }

        /** What {@code r} is about to be sent comes with these addresses. */
        private void giveGrants(ActivityRecord r) {
            for (UriGrants.Needed n : r.grants) {
                mUriGrants.give(n, r.token, r.pid);
            }
            r.grants.clear();
        }

        private static <T> List<T> take(List<T> waiting) {
            if (waiting.isEmpty()) {
                return null;
            }
            List<T> l = new ArrayList<>(waiting);
            waiting.clear();
            return l;
        }

        /** What waits for {@code r}, which is to be resumed after it: results, then intents. */
        private List<ClientTransactionItem> waiting(ActivityRecord r) {
            List<ClientTransactionItem> items = new ArrayList<>();
            giveGrants(r);
            List<ResultInfo> results = take(r.results);
            if (results != null) {
                items.add(new ActivityResultItem(r.token, results));
            }
            List<ReferrerIntent> intents = take(r.newIntents);
            if (intents != null) {
                items.add(new NewIntentItem(r.token, intents, true /* resume */));
            }
            return items;
        }

        @Override
        public boolean shapesWindow(ActivityRecord r) {
            return r.requestedOrientation != ActivityInfo.SCREEN_ORIENTATION_BEHIND
                    && (r.opaque || !orientation(r.requestedOrientation).equals(UNSPECIFIED));
        }

        /** The activity whose attributes the window of {@code r} has. */
        private ActivityRecord shaping(ActivityRecord r) {
            ActivityRecord a = mLifecycle.shaping(
                    mTasks.stack(r.component.getPackageName(), r.pid, r.window));
            return a != null ? a : r;
        }

        /** What the window of {@code r} should have now. */
        private String wantedAttributes(ActivityRecord r) {
            ActivityRecord a = shaping(r);
            return windowAttributes(a) + " " + hold(a, mWindowAttributes.get(r.run()));
        }

        /** Whether and how {@code a} keeps its size, for a window last told {@code told}. */
        private String hold(ActivityRecord a, String told) {
            if (!holdsSize(a)) {
                return SizeHold.NONE;
            }
            if (a.hold == 0) {
                a.hold = ++mHolds;
            }
            String last = told != null ? told.substring(told.lastIndexOf(' ') + 1) : null;
            Configuration c = a.sizedHold == a.hold ? a.override : null;
            Rect b = c != null ? c.windowConfiguration.getBounds() : new Rect();
            boolean turned = ActivityInfo.isFixedOrientationLandscape(a.requestedOrientation)
                    != b.width() > b.height();
            return turned ? SizeHold.word(a.hold, last, 0, 0, 0)
                    : SizeHold.word(a.hold, last, b.width(), b.height(), c != null
                            ? c.densityDpi : 0);
        }

        private void askWindow(ActivityRecord r, String attributes) {
            mWindowAttributes.put(r.run(), attributes);
            Control.reply("activity " + r.run().words() + " " + attributes);
        }

        @Override
        public long prepare(ActivityRecord r, long now) {
            // The window takes the activity's attributes first, so the
            // activity starts with its window's configuration. One that
            // comes back asks only when another one changed them.
            if (mWindows.opening(r.pid, r.window)) {
                // windowOpened or windowRefused goes on.
                return now + WINDOW_WAIT_MS;
            }
            boolean created = r.life.state() != ActivityLife.State.INITIALIZING;
            if (r.prepareUntil == 0) {
                if (!created && r.sizedHold != 0) {
                    // A new instance opens at the size its window has now.
                    r.hold = 0;
                    r.sizedHold = 0;
                }
                String wanted = wantedAttributes(r);
                if (created && wanted.equals(mWindowAttributes.get(r.run()))) {
                    return 0;
                }
                r.configsSeen = mControl.taskConfigCount(r.run());
                r.prepareUntil = now + TASK_CONFIG_WAIT_MS;
                askWindow(r, wanted);
                return r.prepareUntil;
            }
            if (mControl.taskConfigCount(r.run()) == r.configsSeen && now < r.prepareUntil) {
                return r.prepareUntil;
            }
            if (created) {
                r.prepareUntil = 0;
            }
            return 0;
        }

        @Override
        public long reshape(ActivityRecord r, long now) {
            String wanted = wantedAttributes(r);
            if (wanted.equals(mWindowAttributes.get(r.run()))) {
                return ActivityLife.NEVER;
            }
            long at = r.reshapedAt + Lifecycle.RESHAPE_INTERVAL_MS;
            if (now < at) {
                return at;
            }
            r.reshapedAt = now;
            askWindow(r, wanted);
            return ActivityLife.NEVER;
        }

        @Override
        public boolean launch(ActivityRecord r, boolean resume) {
            String packageName = r.component.getPackageName();
            r.prepareUntil = 0;
            // The number first: a change that comes while the rest is read
            // counts as one after it.
            r.configuration = mConfigurations.getOrDefault(packageName, 0);
            r.launch = ++mLaunches;
            TaskConfig task = mControl.taskConfig(r.run());
            Given given = processConfiguration(r.process, r.pid, r, task);
            Configuration global = given.process;
            Configuration override = LocaleManagerService.overrideConfiguration(task,
                    packageName);
            r.global = global;
            r.override = override;
            heldConfiguration(r);
            r.sizedHold = shaping(r) == r ? r.hold : 0;
            PROCESS_CONFIG.put(r.pid, given);
            r.launching();
            giveGrants(r);
            LaunchActivityItem launch = new LaunchActivityItem(r.token, r.intent,
                    System.identityHashCode(r), r.info, global, override,
                    0 /* deviceId */, r.launchedFromPackage /* referrer */,
                    null /* voiceInteractor */,
                    ActivityManager.PROCESS_STATE_TOP, r.state, r.persistentState,
                    take(r.results), take(r.newIntents),
                    null /* sceneTransitionInfo */, true /* isForward */,
                    null /* profilerInfo */, new Binder() /* assistToken */, mClient,
                    new Binder() /* shareableActivityToken */, false /* launchedFromBubble */,
                    null /* taskFragmentToken */, new Binder() /* initialCallerInfoAccessToken */,
                    windowInfo(task), Display.DEFAULT_DISPLAY);
            Slog.i(TAG, "launching " + r.component.flattenToShortString() + " in pid " + r.pid
                    + (task != null ? " in a " + task.screenWidthDp + "x" + task.screenHeightDp
                            + " dp window" : " without a task window"));
            return send(r, launch, resume ? resumed(r, true) : paused(r, false, false));
        }

        @Override
        public boolean resume(ActivityRecord r) {
            List<ClientTransactionItem> items = waiting(r);
            items.add(resumed(r, false));
            return send(r, items.toArray(new ClientTransactionItem[0]));
        }

        @Override
        public boolean start(ActivityRecord r) {
            return send(r, new StartActivityItem(r.token, null /* sceneTransitionInfo */));
        }

        @Override
        public boolean pause(ActivityRecord r, boolean finishing, boolean userLeaving) {
            return send(r, paused(r, finishing, userLeaving));
        }

        @Override
        public boolean stop(ActivityRecord r) {
            boolean sent = send(r, new StopActivityItem(r.token));
            // A change it did not get before: the process does not wait
            // for it any more (onTaskConfig).
            follow(r.process, r.pid, r.app);
            return sent;
        }

        @Override
        public boolean destroy(ActivityRecord r, boolean finishing) {
            Slog.i(TAG, (finishing ? "finishing " : "releasing ")
                    + r.component.flattenToShortString());
            return send(r, new DestroyActivityItem(r.token, finishing));
        }

        @Override
        public void topResumed(ActivityRecord r, boolean top) {
            send(r, new TopResumedActivityChangeItem(r.token, top));
        }

        @Override
        public void deliver(ActivityRecord r) {
            List<ClientTransactionItem> items = waiting(r);
            if (!items.isEmpty()) {
                send(r, items.toArray(new ClientTransactionItem[0]));
            }
        }

        @Override
        public void gone(ActivityRecord r) {
            forget(r);
        }

        @Override
        public boolean configure(ActivityRecord r, boolean resume) {
            String packageName = r.component.getPackageName();
            int latest = mConfigurations.getOrDefault(packageName, 0);
            if (r.configuration == latest) {
                return false;
            }
            boolean shapes = shaping(r) == r;
            if (!shapes && holdsSize(r)) {
                // The window has the size of the one above it: this one
                // keeps its own until the window has it again.
                return false;
            }
            r.configuration = latest;
            TaskConfig task = mControl.taskConfig(r.run());
            // The process first, as WindowProcessController does, and from
            // the same report of the window.
            follow(r.process, r.pid, r.app, r, task);
            Given given = PROCESS_CONFIG.get(r.pid);
            if (given == null) {
                // The process ended.
                return false;
            }
            Configuration global = given.process;
            Configuration override = LocaleManagerService.overrideConfiguration(task,
                    packageName);
            Configuration last = r.merged();
            Configuration now = new Configuration(global);
            now.updateFrom(override);
            int decision = ConfigChanges.decide(last, now, r.info, r.buckets);
            int changes = ConfigChanges.changes(last, now, r.buckets);
            r.sizedHold = shapes ? r.hold : 0;
            if (decision == ConfigChanges.NONE) {
                return false;
            }
            boolean relaunch = decision == ConfigChanges.RELAUNCH;
            boolean sent;
            if (relaunch) {
                // An activity that shows keeps its window until the new
                // instance draws.
                boolean preserve = r.life.state() != ActivityLife.State.STOPPED;
                if (resume) {
                    giveGrants(r);
                }
                sent = send(r, new ActivityRelaunchItem(r.token,
                        resume ? take(r.results) : null, resume ? take(r.newIntents) : null,
                        changes,
                        new MergedConfiguration(global, override), preserve,
                        windowInfo(task), Display.DEFAULT_DISPLAY),
                        resume ? resumed(r, true) : paused(r, false, false));
            } else {
                sent = send(r, new ActivityConfigurationChangeItem(r.token, override,
                        windowInfo(task), Display.DEFAULT_DISPLAY));
            }
            if (!sent) {
                return false;
            }
            r.global = global;
            r.override = override;
            heldConfiguration(r);
            Slog.i(TAG, r.component.flattenToShortString() + ": "
                    + ConfigChanges.name(decision) + " for "
                    + Configuration.configurationDiffToString(changes)
                    + (task != null ? " (" + task.screenWidthDp + "x" + task.screenHeightDp
                            + " dp)" : ""));
            Control.reply("configured " + r.run().process().words() + " "
                    + r.component.flattenToShortString() + " " + ConfigChanges.name(decision)
                    + " " + Integer.toHexString(changes));
            return relaunch;
        }
    }

    /**
     * The window {@code run} is there: a process without one has its first
     * again, or a further one opened and what waits for it starts.
     */
    void windowOpened(ProcessRun run) {
        List<ActivityRecord> waiting;
        synchronized (this) {
            if (run.window == AppWindows.FIRST) {
                mWindows.first(run.pid);
                return;
            }
            if (!mWindows.opened(run.pid, run.window)) {
                return;
            }
            waiting = mTasks.stack(run.key.packageName, run.pid, run.window);
            if (waiting.isEmpty()) {
                // Who asked for it finished meanwhile.
                giveUpWindow(run);
                return;
            }
        }
        for (ActivityRecord r : waiting) {
            reportTitle(r);
        }
        reconcile(run);
    }

    /**
     * sysd closed the window {@code run} itself: its activities did not
     * finish in time after the user closed it. They go on finishing; the
     * process has the other windows.
     */
    void windowClosed(ProcessRun run) {
        synchronized (this) {
            if (!mWindows.closed(run.pid, run.window)) {
                return;
            }
            mWindowAttributes.remove(run);
            WindowSession.INPUT_FOCUS.closed(run);
            mTitles.closed(run);
            follow(run.pid);
        }
        Slog.w(TAG, "window " + run + " closed before its activities finished");
    }

    /** Whether {@code r} finishes, or its window closes. */
    private synchronized boolean leaving(ActivityRecord r) {
        return mTasks.isFinishing(r) || closing(r);
    }

    /** Whether the user closed the window of {@code r}. */
    private synchronized boolean closing(ActivityRecord r) {
        return mWindows.closing(r.pid, r.window);
    }

    /**
     * {@code r} finishes: its result goes to the activity it belongs to
     * (startActivityForResult), and when it was on top, the one below it
     * resumes before {@code r} is destroyed. Without one below, the window
     * closes.
     */
    void finish(ActivityRecord r, int resultCode, Intent resultData) {
        finish(r, alone(r), resultCode, resultData, resultGrants(r, resultData));
    }

    /**
     * The addresses {@code resultData} of {@code r} grants the activity that
     * gets its result, or null. A SecurityException to the app when it may
     * not grant one, as on Android. Not with the lock held: sysd may be
     * asked.
     */
    private UriGrants.Needed resultGrants(ActivityRecord r, Intent resultData) {
        String to;
        synchronized (this) {
            to = r.resultTo != null && r.resultTo.systemAnswer == null
                    ? r.resultTo.component.getPackageName() : null;
        }
        return to != null ? mUriGrants.needed(r.uid, to, resultData) : null;
    }

    /** For {@link #finish}: {@code r} alone finishes. */
    private Supplier<List<ActivityRecord>> alone(ActivityRecord r) {
        return () -> {
            boolean first = !mTasks.isFinishing(r);
            mTasks.finish(r);
            return first ? List.of(r) : List.of();
        };
    }

    /**
     * Up from {@code r} to {@code dest} ({@code Activity.navigateUpTo}), as
     * {@code Task.navigateUpTo} does it: {@code r} finishes with its result,
     * and so do the activities below it down to the parent, the topmost
     * instance of {@code dest}'s component in the task (with
     * RESULT_CANCELED); without one, only {@code r} finishes. Then
     * {@code dest} is started on the parent as the app's start: a
     * {@code singleTop} parent or {@code FLAG_ACTIVITY_CLEAR_TOP} gets it
     * as a new intent, otherwise a new instance replaces the parent, which
     * finishes. Returns whether the parent was in the task and got the
     * intent.
     */
    boolean navigateUpTo(ActivityRecord r, Intent dest, String resolvedType, int resultCode,
            Intent resultData) {
        UriGrants.Needed grants = resultGrants(r, resultData);
        ActivityRecord parent = null;
        boolean found = false;
        synchronized (this) {
            if (r.app == null || !r.life.alive() || mTasks.taskOf(r) == null) {
                return false;
            }
            List<ActivityRecord> below = mTasks.below(r);
            ComponentName cn = dest.getComponent();
            for (ActivityRecord a : below) {
                if (cn != null && a.component.equals(cn)) {
                    parent = a;
                    found = true;
                    break;
                }
            }
            if (parent == null && !below.isEmpty()) {
                parent = below.get(0);
            }
        }
        ActivityRecord stop = parent;
        // Nothing is brought to its state until the parent got the intent:
        // the parent does not resume in between.
        Set<ActivityRecord> changed = finishMarked(r, () -> mTasks.finishDownTo(r, stop),
                resultCode, resultData, grants);
        if (found) {
            Start s = new Start(Origin.APP, r.uid, r.component.getPackageName(), r.uid,
                    new Intent(dest), resolvedType);
            s.source = parent;
            int res;
            try {
                res = start(List.of(s));
            } catch (RuntimeException e) {
                reconcile(changed);
                throw e;
            }
            found = res >= ActivityManager.START_SUCCESS
                    && res < ActivityManager.START_SUCCESS + 100;
            if (res == ActivityManager.START_SUCCESS) {
                changed.addAll(finishMarked(parent, alone(parent), Activity.RESULT_CANCELED,
                        null, null));
            }
        }
        reconcile(changed);
        return found;
    }

    /** Whether Up from {@code r} needs a new task ({@link Tasks#shouldUpRecreate}). */
    synchronized boolean shouldUpRecreateTask(ActivityRecord r, String destAffinity) {
        return mTasks.shouldUpRecreate(r, destAffinity);
    }

    // --- an app's own tasks (AppTasks) ---------------------------------------------

    @Override
    public List<IBinder> getAppTasks(String callingPackage) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        List<IBinder> out = new ArrayList<>();
        synchronized (this) {
            for (Tasks.Task<ActivityRecord> t : tasksOf(uid)) {
                out.add(new AppTasks.AppTask(this, t.id, uid).asBinder());
            }
        }
        return out;
    }

    /** The caller's own tasks, as for every app without REAL_GET_TASKS. */
    @Override
    public List<ActivityManager.RunningTaskInfo> getTasks(int maxNum,
            boolean filterOnlyVisibleRecents, boolean keepIntentExtra, int displayId) {
        List<ActivityManager.RunningTaskInfo> out = new ArrayList<>();
        int uid = Binder.getCallingUid();
        synchronized (this) {
            for (Tasks.Task<ActivityRecord> t : tasksOf(uid)) {
                if (out.size() >= maxNum) {
                    break;
                }
                ActivityManager.RunningTaskInfo info = new ActivityManager.RunningTaskInfo();
                describe(info, t, keepIntentExtra);
                info.id = t.id;
                out.add(info);
            }
        }
        return out;
    }

    /** As {@link #getTasks}: there is no list of recent tasks beyond the living ones. */
    @Override
    public ParceledListSlice<ActivityManager.RecentTaskInfo> getRecentTasks(int maxNum,
            int flags, int userId) {
        List<ActivityManager.RecentTaskInfo> all = recentTasksOf(Binder.getCallingUid(),
                Tasks.INVALID_TASK);
        return new ParceledListSlice<>(
                new ArrayList<>(all.subList(0, Math.max(0, Math.min(maxNum, all.size())))));
    }

    @Override
    public void moveTaskToFront(IApplicationThread app, String callingPackage, int task,
            int flags, Bundle options) {
        int uid = Binder.getCallingUid();
        if (Permissions.check(android.Manifest.permission.REORDER_TASKS, uid)
                != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("Permission Denial: moveTaskToFront() from uid " + uid
                    + " requires android.permission.REORDER_TASKS");
        }
        Callers.checkPackage(mControl, uid, callingPackage);
        taskToFrontOf(uid, task);
    }

    /** The tasks of the app {@code uid}, the front one first; with the lock held. */
    private List<Tasks.Task<ActivityRecord>> tasksOf(int uid) {
        List<String> packages = new ArrayList<>();
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            packages.add(p.name);
        }
        return mTasks.ofPackages(packages);
    }

    /** The task {@code id} if it is one of the app {@code uid}; with the lock held. */
    private Tasks.Task<ActivityRecord> taskOf(int uid, int id) {
        for (Tasks.Task<ActivityRecord> t : tasksOf(uid)) {
            if (t.id == id) {
                return t;
            }
        }
        return null;
    }

    private void describe(android.app.TaskInfo info, Tasks.Task<ActivityRecord> t,
            boolean extras) {
        ActivityRecord top = t.top();
        String packageName = top.component.getPackageName();
        int state = processStateOf(top);
        Lifecycle.Window window = mControl.windowState(top.run());
        boolean visible = state >= 0
                && state <= ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND
                && window != Lifecycle.Window.MINIMIZED;
        AppTasks.describe(info, t, extras, visible,
                visible && window == Lifecycle.Window.FOCUSED
                        && mTasks.top(packageName, top.pid, top.window) == top,
                (ActivityManager.TaskDescription) t.description);
    }

    /** The tasks of the app {@code uid}; only {@code id} unless it is INVALID_TASK. */
    synchronized List<ActivityManager.RecentTaskInfo> recentTasksOf(int uid, int id) {
        List<ActivityManager.RecentTaskInfo> out = new ArrayList<>();
        for (Tasks.Task<ActivityRecord> t : tasksOf(uid)) {
            if (id == Tasks.INVALID_TASK || id == t.id) {
                ActivityManager.RecentTaskInfo info = new ActivityManager.RecentTaskInfo();
                describe(info, t, true);
                info.id = t.id;
                info.persistentId = t.id;
                out.add(info);
            }
        }
        return out;
    }

    /** The task {@code id} of the app {@code uid} finishes; false when there is none. */
    boolean removeTaskOf(int uid, int id) {
        ActivityRecord top;
        synchronized (this) {
            Tasks.Task<ActivityRecord> t = taskOf(uid, id);
            if (t == null) {
                return false;
            }
            top = t.top();
        }
        finishTask(top);
        return true;
    }

    /** The task {@code id} of the app {@code uid} and its window come forward. */
    void taskToFrontOf(int uid, int id) {
        Set<ActivityRecord> changed = new HashSet<>();
        synchronized (this) {
            Tasks.Task<ActivityRecord> t = taskOf(uid, id);
            if (t == null) {
                Slog.w(TAG, "moveTaskToFront: uid " + uid + " has no task " + id);
                return;
            }
            if (!ActivityStarts.allowed(Origin.APP, seen(uid), seen(uid), false)) {
                Slog.w(TAG, "moveTaskToFront of uid " + uid
                        + " in the background: not done");
                return;
            }
            if (mTasks.toFront(t)) {
                changed.addAll(mActivities.values());
            }
            ActivityRecord top = t.top();
            if (top.app != null) {
                focus(top.run());
            }
        }
        reconcile(changed);
    }

    /** {@code AppTask.startActivity}: {@code intent} on top of the task {@code id}. */
    int startInTask(int uid, int id, String packageName, Intent intent, String type) {
        Callers.checkPackage(mControl, uid, packageName);
        Start s = new Start(Origin.APP, uid, packageName, uid, intent, type);
        synchronized (this) {
            Tasks.Task<ActivityRecord> t = taskOf(uid, id);
            if (t == null) {
                throw new IllegalArgumentException("Unable to find task ID " + id);
            }
            s.source = t.top();
        }
        return start(List.of(s));
    }

    /** {@code r}'s whole task finishes and is removed (finishAndRemoveTask). */
    void finishTask(ActivityRecord r) {
        ActivityRecord root;
        synchronized (this) {
            root = taskRoot(r);
        }
        finish(r, () -> mTasks.finishTask(r), Activity.RESULT_CANCELED, null,
                null);
        if (root != null) {
            mRemovedTasks.taskRemoved(root.component.getPackageName(),
                    new Intent(root.intent));
        }
    }

    /** {@code r} and those of its affinity below it finish. */
    void finishAffinity(ActivityRecord r) {
        finish(r, () -> mTasks.finishAffinity(r), Activity.RESULT_CANCELED, null, null);
    }

    /**
     * {@code which} finishes activities of {@code r}'s task and returns
     * them; the result of {@code r} is given with the addresses
     * {@code grants}, that of the others canceled.
     */
    private void finish(ActivityRecord r, Supplier<List<ActivityRecord>> which, int resultCode,
            Intent resultData, UriGrants.Needed grants) {
        reconcile(finishMarked(r, which, resultCode, resultData, grants));
    }

    /**
     * {@link #finish} without bringing the activities to their states:
     * returns those to {@link #reconcile}.
     */
    private Set<ActivityRecord> finishMarked(ActivityRecord r,
            Supplier<List<ActivityRecord>> which, int resultCode, Intent resultData,
            UriGrants.Needed grants) {
        Set<ActivityRecord> changed = new HashSet<>();
        changed.add(r);
        synchronized (this) {
            changed.addAll(mTasks.members(r));
            List<ActivityRecord> finished = which.get();
            if (finished.contains(r) && r.resultTo != null) {
                ActivityRecord to = r.resultTo;
                r.resultTo = null;
                addResult(to, r.resultWho, r.requestCode, resultCode, resultData, grants,
                        changed);
            }
            finishAll(finished, changed);
            comeBack(finished);
        }
        return changed;
    }

    /**
     * Marks the activities {@code all}, which the tasks say finish, and
     * cancels the results they owe. When a window has none left, it
     * closes once they are destroyed, or after
     * {@link #DESTROY_WAIT_MS}. {@code changed} gets the activities of
     * other processes this reaches. With the lock held.
     */
    private void finishAll(List<ActivityRecord> all, Set<ActivityRecord> changed) {
        for (ActivityRecord r : all) {
            r.life.finish();
        }
        Set<ProcessRun> windows = new HashSet<>();
        for (ActivityRecord r : all) {
            if (r.resultTo != null) {
                ActivityRecord to = r.resultTo;
                r.resultTo = null;
                addResult(to, r.resultWho, r.requestCode, Activity.RESULT_CANCELED, null,
                        null, changed);
            }
            changed.add(r);
            mSeen.put(r.uid, SystemClock.uptimeMillis());
            if (r.app == null) {
                // It still waits for its process: there is nothing to destroy.
                forget(r);
            } else {
                windows.add(r.run());
            }
        }
        windows.forEach(run -> {
            if (!mTasks.running(run.key.packageName, run.pid, run.window)) {
                // In a problem report this tells an app that closed its own
                // screens from one that ended.
                Slog.w(TAG, "process " + run + " finished its last activity: "
                        + all.stream().filter(r -> r.app != null && r.run().equals(run))
                                .map(r -> r.component.flattenToShortString())
                                .collect(java.util.stream.Collectors.joining(", ")));
                mTimer.schedule(() -> closeIfEmpty(run, true), DESTROY_WAIT_MS,
                        TimeUnit.MILLISECONDS);
            }
        });
    }

    /**
     * When the activities {@code finished} leave one of another window on
     * top of their task (another app's, or of another process), that window
     * comes forward, if the user was in theirs. With the lock held.
     */
    private void comeBack(List<ActivityRecord> finished) {
        for (ActivityRecord r : finished) {
            Tasks.Task<ActivityRecord> task = mTasks.taskOf(r);
            ActivityRecord next = task != null ? task.top() : null;
            if (next != null && next.app != null && r.app != null
                    && !next.run().equals(r.run())
                    && mControl.windowState(r.run()) == Lifecycle.Window.FOCUSED) {
                focus(next.run());
                return;
            }
        }
    }

    /**
     * {@code to} gets a result and the addresses it grants (or null), unless
     * it finishes; with the lock held.
     */
    private static void addResult(ActivityRecord to, String who, int requestCode,
            int resultCode, Intent data, UriGrants.Needed grants, Set<ActivityRecord> changed) {
        if (to.systemAnswer != null) {
            to.systemAnswer.result(resultCode, data);
        } else if (to.life.alive()) {
            to.results.add(new ResultInfo(who, requestCode, resultCode, data));
            if (grants != null) {
                to.grants.add(grants);
            }
            changed.add(to);
        }
    }

    /** {@code r}, which is resumed or waits for it, gets a result. */
    void deliverResult(ActivityRecord r, String who, int requestCode, int resultCode,
            Intent data) {
        if (r.systemAnswer != null) {
            r.systemAnswer.result(resultCode, data);
            return;
        }
        synchronized (this) {
            if (!r.life.alive()) {
                return;
            }
            r.results.add(new ResultInfo(who, requestCode, resultCode, data));
        }
        reconcile(r);
    }

    /**
     * Something of the system opens in front of {@code r} (a settings page,
     * the credential dialog): it stays paused until as many calls of
     * {@link #release}. False when it finished.
     */
    boolean hold(ActivityRecord r) {
        synchronized (this) {
            if (!r.life.alive()) {
                return false;
            }
            r.holds++;
        }
        reconcile(r);
        return true;
    }

    void release(ActivityRecord r) {
        synchronized (this) {
            r.holds--;
        }
        reconcile(r);
    }

    /** The app reported that {@code r} reached {@code state}. */
    void reported(ActivityRecord r, ActivityLife.State state) {
        boolean expected;
        synchronized (this) {
            expected = r.life.report(state, SystemClock.uptimeMillis());
            r.answered();
            if (state == ActivityLife.State.RESUMED) {
                mLosses.resumed(r.process);
            }
        }
        Slog.i(TAG, r.component.flattenToShortString() + " "
                + state.name().toLowerCase(java.util.Locale.ROOT)
                + (r.life.finishing() ? " (finishing)" : expected ? "" : " (not expected)"));
        reconcile(r);
    }

    /** {@code r} stopped, with what it saved. */
    void stopped(ActivityRecord r, Bundle state, PersistableBundle persistentState) {
        synchronized (this) {
            r.state = state;
            r.persistentState = persistentState;
        }
        reported(r, ActivityLife.State.STOPPED);
    }

    /** The main thread of {@code r}'s process was idle after it resumed. */
    void idle(ActivityRecord r) {
        synchronized (this) {
            r.life.idle();
        }
        reconcile(r);
    }

    void relaunched(ActivityRecord r) {
        synchronized (this) {
            r.life.relaunched();
        }
    }

    /**
     * Destroys the instance of a stopped activity, which stays in its task:
     * a new one gets its saved state when the user comes back to it
     * ({@code Activity.releaseInstance}). False when it is not stopped.
     */
    boolean releaseInstance(ActivityRecord r) {
        synchronized (this) {
            if (!r.life.alive() || r.life.state() != ActivityLife.State.STOPPED
                    || !r.life.destroy(ActivityLife.NEVER, () -> mApp.destroy(r, false))) {
                return false;
            }
            // The app reports only the destruction of one that finishes; a
            // launch of the new instance comes after this one's end.
            r.life.destroyed();
            // The process follows an activity that is there; this one again
            // when its next instance is launched.
            r.launch = 0;
            follow(r.process, r.pid, r.app);
            return true;
        }
    }

    /**
     * {@code r} asks for an orientation: its window letterboxes it when it
     * has the other one (ADR 0110), now or when {@code r} is on top.
     */
    void setRequestedOrientation(ActivityRecord r, int requested) {
        synchronized (this) {
            if (r.requestedOrientation == requested) {
                return;
            }
            if (!orientation(r.requestedOrientation).equals(orientation(requested))) {
                // Another shape: it takes a new size.
                r.hold = 0;
            }
            r.requestedOrientation = requested;
        }
        reconcile(r);
    }

    /** {@code r} became translucent or opaque ({@code Activity.setTranslucent}). */
    boolean setOpaque(ActivityRecord r, boolean opaque) {
        synchronized (this) {
            if (r.opaque == opaque) {
                return false;
            }
            r.opaque = opaque;
        }
        reconcile(r);
        return true;
    }

    /** Whether nothing opaque is above {@code r} (a translucent activity asks). */
    synchronized boolean willBeVisible(ActivityRecord r) {
        List<ActivityRecord> stack = mTasks.stack(r.component.getPackageName(), r.pid,
                r.window);
        for (int i = stack.size() - 1; i >= 0; i--) {
            ActivityRecord a = stack.get(i);
            if (a == r) {
                return r.life.alive();
            }
            if (a.life.alive() && a.opaque) {
                return false;
            }
        }
        return false;
    }

    /** What an unhandled Back in {@code r} does. */
    synchronized Tasks.Back back(ActivityRecord r) {
        return mTasks.back(r);
    }

    synchronized boolean isRoot(ActivityRecord r) {
        return mTasks.isRoot(r);
    }

    synchronized boolean isTopOfTask(ActivityRecord r) {
        return mTasks.isTop(r);
    }

    /** The id of {@code r}'s task, or -1. */
    synchronized int taskId(ActivityRecord r) {
        return mTasks.idOf(r);
    }

    /**
     * Moves {@code r}'s task to the back: sysd minimizes each window that
     * shows it, and the windows' states stop the activities.
     */
    void toBack(ActivityRecord r) {
        Slog.i(TAG, "task of " + r.component.flattenToShortString() + " to the back");
        List<ProcessRun> runs = new ArrayList<>();
        synchronized (this) {
            for (ActivityRecord a : mTasks.shownBy(r)) {
                runs.add(a.run());
            }
        }
        for (ProcessRun run : runs) {
            Control.reply("task-to-back " + run.words());
        }
    }

    /**
     * Closes the window {@code run} when it has no activity left: when the
     * last one was destroyed, or ({@code late}) when one is still not after
     * {@link #DESTROY_WAIT_MS}. Not late when the user closed the window:
     * it is hidden already, and an app that does not answer is not one to
     * keep. sysd ends it when it hears nothing in time.
     */
    private void closeIfEmpty(ProcessRun run, boolean late) {
        String packageName = run.key.packageName;
        int pid = run.pid;
        synchronized (this) {
            // A late check finds nothing when all were destroyed in time
            // (the window is closed) or the process ended. An activity can be
            // reported destroyed while its process ends: nothing is left to
            // close then. One that still opens closes when it is there.
            if (mProcesses.byPid(pid) == null
                    || mTasks.running(packageName, pid, run.window)
                    || !mWindows.has(pid, run.window)
                    || mWindows.opening(pid, run.window)
                    || late != mTasks.finishing(packageName, pid, run.window)
                    || (late && mWindows.closing(pid, run.window))) {
                return;
            }
            giveUpWindow(run);
        }
    }

    /**
     * Has sysd close the window {@code run}, which has no activity left.
     * Called with the lock held since that was looked at: a start in between
     * would put its activity into a window that goes.
     */
    private void giveUpWindow(ProcessRun run) {
        boolean last;
        synchronized (this) {
            if (!mWindows.giveUpEmpty(run.pid, run.window,
                    w -> mTasks.running(run.key.packageName, run.pid, w))) {
                return;
            }
            mWindowAttributes.remove(run);
            WindowSession.INPUT_FOCUS.closed(run);
            mTitles.closed(run);
            last = !mWindows.any(run.pid);
            if (last) {
                emptied(run);
            }
            // With the lock held: the line of a start that finds the window
            // gone comes after this one, or sysd would bring the window
            // forward for it and then close it.
            Control.reply("task-empty " + run.words());
        }
        if (!last) {
            Slog.i(TAG, "window " + run + " has no activity left");
        }
    }

    /** The process of {@code run} has no window any more. */
    private void emptied(ProcessRun run) {
        Slog.i(TAG, "process " + run.pid + " of " + run.key.packageName
                + " has no activity left");
        // The process counts as one without a window before sysd hears of
        // it: an activity started from now on gets a new process.
        if (mEmptyProcesses != null) {
            mEmptyProcesses.activitiesGone(run.key.packageName, run.pid);
        }
    }

    /** The process got its window, but there is nothing to show in it. */
    void nothingToShow(ProcessRun run) {
        synchronized (this) {
            if (mTasks.running(run.key.packageName, run.pid, Tasks.ANY_WINDOW)) {
                return;
            }
            giveUpWindow(run);
        }
    }

    /**
     * How long the end of a process waits for sysd's word on it, which
     * comes after the programs of the process ended and its output was read
     * (7 s at most).
     */
    private static final long EXIT_WAIT_MS = 10_000;
    private final ActivityLife.Losses<ProcessKey> mLosses = new ActivityLife.Losses<>();
    /** How many processes were asked for; with {@code this} held. */
    private long mRequests;
    /** Activities to start again in a new process, by the pid of the one that ended. */
    private final Map<Integer, List<ActivityRecord>> mLost = new HashMap<>();
    /** Why processes ended ({@code process-exit}) whose end was not handled yet. */
    private final Map<Integer, String> mExitWords = new java.util.LinkedHashMap<>() {
        @Override
        protected boolean removeEldestEntry(Map.Entry<Integer, String> eldest) {
            return size() > 64;
        }
    };

    /**
     * sysd's word on the end of the process {@code pid}: what it did not get
     * to start is started again, unless it crashed or someone ended it
     * ({@link ActivityLife#startsAgain}). Comes before or after {@link #processDied}; not on the thread that reads sysd's lines.
     */
    void processExited(int pid, String word) {
        List<ActivityRecord> lost;
        synchronized (this) {
            lost = mLost.remove(pid);
            if (lost == null) {
                mExitWords.put(pid, word);
                return;
            }
        }
        startAgain(lost, word);
    }

    /**
     * Starts the activities {@code lost} again, whose process ended for
     * {@code word} before it handled their launch, as Android does
     * (ActivityRecord.handleAppDied). An app that restarts itself ends its
     * process right after, or while, it starts its first activity.
     */
    private void startAgain(List<ActivityRecord> lost, String word) {
        ProcessKey key = lost.get(0).process;
        Set<ActivityRecord> changed = new HashSet<>();
        synchronized (this) {
            // Not what another start took along meanwhile, or what finished.
            lost.removeIf(r -> r.app != null || !r.life.alive()
                    || mActivities.get(r.token) != r);
            if (lost.isEmpty()) {
                return;
            }
            if (ActivityLife.startsAgain(word)) {
                ActivityRecord first = lost.get(0);
                Slog.w(TAG, "the process of " + first.component.flattenToShortString()
                        + " ended (" + word + ") before it was started: it starts again");
                AppProcess p = processOf(key);
                if (p == null) {
                    request(first, new ArrayList<>(lost), !mRequested.containsKey(key),
                            first.asked);
                    return;
                }
                for (ActivityRecord r : lost) {
                    give(r, p.app, p.pid);
                    changed.addAll(mTasks.members(r));
                }
                focus(first.run());
            }
        }
        if (changed.isEmpty()) {
            notStarted(key, lost);
        } else {
            reconcile(changed);
        }
    }

    /** The process {@code pid} ended: its activities are gone, or start again. */
    void processDied(int pid) {
        Set<ActivityRecord> changed = new HashSet<>();
        List<ActivityRecord> lost = new ArrayList<>();
        String word;
        synchronized (this) {
            for (ActivityRecord r : new ArrayList<>(mActivities.values())) {
                if (r.pid == pid) {
                    // Those of other apps it shared tasks with.
                    changed.addAll(mTasks.members(r));
                }
            }
            boolean stopped = mControl.stops().fromStopped(pid);
            long now = SystemClock.uptimeMillis();
            for (ActivityRecord r : mActivities.values()) {
                if (r.pid == pid && !stopped && visible(r.uid)) {
                    // An app that restarts itself by an alarm starts within that time.
                    mSeen.put(r.uid, now);
                }
            }
            // Counted once for the process.
            List<ActivityRecord> gone = mTasks.processDied(pid,
                    r -> !stopped && r.life.startAgain()
                            && (!lost.isEmpty() || mLosses.again(r.process, now))
                            && lost.add(r));
            PROCESS_CONFIG.remove(pid);
            for (ActivityRecord r : lost) {
                mUriGrants.end(r.token);
                r.waitAgain();
                if (gone.contains(r.resultTo)) {
                    r.resultTo = null;
                }
            }
            for (ActivityRecord r : gone) {
                r.life.finish();
                r.life.destroyed();
                mActivities.remove(r.token);
                HELD_CONFIG.remove(r.token);
                mUriGrants.end(r.token);
            }
            if (!gone.isEmpty()) {
                formsGone();
            }
            for (ActivityRecord r : gone) {
                if (r.resultTo != null) {
                    addResult(r.resultTo, r.resultWho, r.requestCode, Activity.RESULT_CANCELED,
                            null, null, changed);
                    r.resultTo = null;
                }
            }
            changed.removeAll(gone);
            changed.removeAll(lost);
            word = mExitWords.remove(pid);
            if (!lost.isEmpty() && word == null) {
                mLost.put(pid, lost);
                mTimer.schedule(() -> {
                    synchronized (this) {
                        if (!mLost.remove(pid, lost)) {
                            return;
                        }
                    }
                    // Not known to be the app's own end: it may have crashed.
                    notStarted(lost.get(0).process, lost);
                }, EXIT_WAIT_MS, TimeUnit.MILLISECONDS);
            }
            mProcesses.removePid(pid);
            mWindows.ended(pid);
            mTitles.ended(pid);
            mWindowAttributes.keySet().removeIf(w -> w.pid == pid);
            WindowSession.INPUT_FOCUS.ended(pid);
        }
        reconcile(changed);
        if (!lost.isEmpty() && word != null) {
            startAgain(lost, word);
        }
    }

    /**
     * The user closed the window of {@code run} (sysd hid it): its
     * activities finish, each through onPause, onStop and onDestroy. sysd
     * hears {@code task-empty} when they are done; it ends a process that
     * does not get there in 3 s. The others go on for what they run, or are
     * cached ({@link ProcessStates}). The task is removed: the package's
     * started services hear onTaskRemoved, or stop when they are declared
     * stopWithTask. With {@code ends}, an app that has no activity in another
     * window is not kept once nobody needs it (ADR 0291).
     */
    @Override
    public void onCloseRequest(ProcessRun run, boolean ends) {
        String packageName = run.key.packageName;
        Set<ActivityRecord> changed = new HashSet<>();
        List<Intent> removed = new ArrayList<>();
        synchronized (this) {
            mWindows.userClosed(run.key);
            for (ActivityRecord r : new ArrayList<>(mActivities.values())) {
                // Those that wait for a further window have no app yet.
                if ((r.app != null || run.window != AppWindows.FIRST) && r.run().equals(run)
                        && mWindows.close(run.pid, run.window)) {
                    ActivityRecord root = taskRoot(r);
                    // A window above the root's: the task goes on in that one.
                    if (root != null && (root.app != null || run.window != AppWindows.FIRST)
                            && root.run().equals(run)) {
                        removed.add(new Intent(root.intent));
                    }
                    changed.addAll(mTasks.members(r));
                    // What it started in other apps' windows goes with it.
                    List<ActivityRecord> all = mTasks.finishWindow(run.pid, run.window);
                    changed.add(r);
                    finishAll(all, changed);
                    comeBack(all);
                }
            }
            // One that never got an activity: nothing answers for it later.
            if ((run.window != AppWindows.FIRST || mWindows.others(run.pid, run.window))
                    && mWindows.usable(run.pid, run.window)) {
                giveUpWindow(run);
            }
            if (ends && mActivities.values().stream().allMatch(
                    r -> !r.component.getPackageName().equals(packageName) || leaving(r))) {
                Slog.i(TAG, packageName + " was closed: it ends once nobody needs it");
                mClosedApps.closed(packageName, true);
            }
        }
        Slog.i(TAG, "the window " + run + " closes");
        reconcile(changed);
        // Closing the window removes its task (ADR 0187): the package's
        // services hear it once, as for one task swiped away on Android.
        if (!removed.isEmpty()) {
            mRemovedTasks.taskRemoved(packageName, removed.get(0));
        }
    }

    /** Windows shows the window of {@code run} as {@code state} now. */
    @Override
    public void onWindowState(ProcessRun run, Lifecycle.Window state) {
        String packageName = run.key.packageName;
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.process.equals(run.key) && r.run().window == run.window) {
                    if (r.handoff != null) {
                        r.handoff.window(state);
                    }
                    if (state == Lifecycle.Window.MINIMIZED) {
                        // The user left it.
                        mSeen.remove(r.uid);
                    }
                }
            }
        }
        reconcile(packageName);
    }

    @Override
    public IActivityClientController getActivityClientController() {
        return mClient;
    }

    /** OpenGL ES 3.0: what ANGLE gives on Direct3D 11 (ADR 0029). */
    static final int GL_ES_VERSION = 0x00030000;

    /**
     * The device's input hardware and its OpenGL ES version, from the
     * caller's configuration as Android's ActivityTaskManagerService answers
     * it: its task window's when it has one, else the display's.
     */
    @Override
    public ConfigurationInfo getDeviceConfigurationInfo() {
        ProcessRun run = mControl.runs().of(Binder.getCallingPid());
        ProcessKey key = run != null ? run.key : null;
        Configuration c = LocaleManagerService.globalConfiguration(mControl.displayFor(key),
                key != null ? key.packageName : null);
        TaskConfig task = mControl.taskConfig(key);
        if (task != null) {
            c = task.merged(c);
        }
        ConfigurationInfo info = new ConfigurationInfo();
        info.reqTouchScreen = c.touchscreen;
        info.reqKeyboardType = c.keyboard;
        info.reqNavigation = c.navigation;
        if (c.navigation == Configuration.NAVIGATION_DPAD
                || c.navigation == Configuration.NAVIGATION_TRACKBALL) {
            info.reqInputFeatures |= ConfigurationInfo.INPUT_FEATURE_FIVE_WAY_NAV;
        }
        if (c.keyboard != Configuration.KEYBOARD_UNDEFINED
                && c.keyboard != Configuration.KEYBOARD_NOKEYS) {
            info.reqInputFeatures |= ConfigurationInfo.INPUT_FEATURE_HARD_KEYBOARD;
        }
        info.reqGlEsVersion = GL_ES_VERSION;
        return info;
    }

    public synchronized ActivityRecord record(IBinder token) {
        return mActivities.get(token);
    }

    /** The app destroyed {@code r}, which finished. */
    void destroyed(ActivityRecord r) {
        boolean empty;
        ProcessRun run = r.run();
        synchronized (this) {
            forget(r);
            empty = mTasks.stack(run.key.packageName, run.pid, run.window).isEmpty();
        }
        if (empty) {
            closeIfEmpty(run, false);
        } else {
            reconcile(run);
        }
    }

    /** Activities are no more: what was typed in their forms goes too. */
    private void formsGone() {
        AutofillManagerService autofill = mAutofill;
        if (autofill != null) {
            autofill.activityGone();
        }
    }

    /** {@code r} is no more; with the lock held. */
    private void forget(ActivityRecord r) {
        r.life.destroyed();
        mActivities.remove(r.token);
        HELD_CONFIG.remove(r.token);
        mTasks.remove(r);
        formsGone();
        // Only now: a stopped activity, and one whose instance was released,
        // keeps its addresses.
        mUriGrants.end(r.token);
        if (r.app != null) {
            follow(r.process, r.pid, r.app);
        }
    }

    /**
     * {@code r} set its task description: kept on its task, as Android
     * does.
     */
    synchronized void setTaskDescription(ActivityRecord r, ActivityManager.TaskDescription td) {
        r.taskDescription = td;
        Tasks.Task<ActivityRecord> task = mTasks.taskOf(r);
        if (task != null) {
            task.description = td;
        }
        // An activity in the background (paused or stopped below another)
        // does not color the title bar; the new top activity sets its
        // description while it is created, before it resumes.
        switch (r.life.state()) {
            case STARTED_LAUNCH:
            case RESUMING:
            case RESUMED:
            case FINISHING:
                reportCaption(r);
                break;
            default:
                break;
        }
    }

    /** The size in pixels an icon of a task is told in. */
    private static final int TASK_ICON_SIZE = 64;

    /**
     * The window of {@code r} is named and pictured after its task (ADR
     * 0270): by the topmost activity in it that says so, as
     * {@code Task.updateTaskDescription} takes them.
     */
    private synchronized void reportTitle(ActivityRecord r) {
        if (r.app == null || !mSeveral.contains(r.component.getPackageName())
                || !mWindows.usable(r.pid, r.window)
                || mWindows.opening(r.pid, r.window)) {
            return;
        }
        String label = null;
        android.graphics.Bitmap icon = null;
        List<ActivityRecord> members = mTasks.members(r);
        for (int i = members.size() - 1; i >= 0; i--) {
            ActivityRecord a = members.get(i);
            ActivityManager.TaskDescription td = a.taskDescription;
            if (td != null && a.life.alive() && a.app != null && a.run().equals(r.run())) {
                label = label != null ? label : td.getLabel();
                icon = icon != null ? icon : td.getInMemoryIcon();
            }
        }
        ProcessRun run = r.run();
        String text = label;
        android.graphics.Bitmap picture = icon;
        mTitles.report(run, text, picture == null ? null : () -> png(picture));
    }

    /** {@code icon} as a small PNG, or null. */
    private static byte[] png(android.graphics.Bitmap icon) {
        if (icon == null || icon.isRecycled() || icon.getWidth() <= 0 || icon.getHeight() <= 0) {
            return null;
        }
        try {
            float scale = Math.min(1f, (float) TASK_ICON_SIZE
                    / Math.max(icon.getWidth(), icon.getHeight()));
            android.graphics.Bitmap small = scale == 1f ? icon
                    : android.graphics.Bitmap.createScaledBitmap(icon,
                            Math.max(1, Math.round(icon.getWidth() * scale)),
                            Math.max(1, Math.round(icon.getHeight() * scale)), true);
            java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
            return small.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, out)
                    ? out.toByteArray() : null;
        } catch (RuntimeException e) {
            Slog.w(TAG, "the icon of a task is not shown", e);
            return null;
        }
    }

    /**
     * Reports the title bar color of {@code r}'s task to sysd (ADR 0166):
     * {@code r} is the resumed activity, or the one being created over it.
     */
    synchronized void reportCaption(ActivityRecord r) {
        ActivityManager.TaskDescription td = r.taskDescription;
        int color = td == null ? CaptionColors.NONE
                : CaptionColors.pick(td.getStatusBarColor(), td.getPrimaryColor());
        if (r.app != null) {
            mCaptions.report(r.run().words(), color);
        }
        reportTitle(r);
    }

    /**
     * The process state of the app process {@code pid} from its activities,
     * as OomAdjuster ranks them: a resumed activity is the top app, a paused
     * one is visible (a finishing one too: it pauses first), stopped ones
     * leave a cached process; -1 without activities. One that is still not
     * destroyed when its window closed without it ({@link #closeIfEmpty},
     * late) counts no more: nobody sees it, and the app may never get there.
     */
    synchronized int activityProcessState(int pid) {
        int best = -1;
        for (ActivityRecord a : mActivities.values()) {
            int st = a.pid == pid && mWindows.has(pid, a.window) ? processStateOf(a) : -1;
            if (st >= 0 && (best < 0 || st < best)) {
                best = st;
            }
        }
        return best;
    }

    /**
     * The task window of the activity that calls from the process
     * {@code pid}, for calls that do not name it: apps ask in
     * {@code onResume} ({@code asks}) and let go in {@code onPause}. Else the
     * window the user was in last.
     */
    synchronized int windowCalling(int pid, boolean asks) {
        int window = AppWindows.NONE;
        for (ActivityRecord a : mTasks.frontFirst()) {
            if (a.pid != pid || !mWindows.has(pid, a.window)) {
                continue;
            }
            boolean moves = switch (a.life.state()) {
                case STARTED_LAUNCH, RESUMING -> asks;
                case PAUSING -> !asks;
                default -> false;
            };
            if (moves) {
                return a.window;
            }
            if (window == AppWindows.NONE) {
                window = a.window;
            }
        }
        return window == AppWindows.NONE ? AppWindows.FIRST : window;
    }

    /** What {@code a} alone gives its process; -1 for nothing. With the lock held. */
    private int processStateOf(ActivityRecord a) {
        switch (a.life.state()) {
            case INITIALIZING:
                return a.app != null && mTasks.isTop(a) ? ActivityManager.PROCESS_STATE_TOP : -1;
            case STARTED_LAUNCH:
            case RESUMING:
            case RESUMED:
                return ActivityManager.PROCESS_STATE_TOP;
            case PAUSING:
            case PAUSED:
            case STOPPING:
            case FINISHING:
                return ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND;
            case STOPPED:
                return ActivityManager.PROCESS_STATE_CACHED_ACTIVITY;
            default:
                return -1;
        }
    }

    /** Whether the process {@code pid} has an activity that is not destroyed. */
    synchronized boolean hasActivities(int pid) {
        for (ActivityRecord a : mActivities.values()) {
            if (a.pid == pid) {
                return true;
            }
        }
        return false;
    }

    synchronized void setSizeBuckets(ActivityRecord r, SizeConfigurationBuckets buckets) {
        r.buckets = buckets;
    }

    private static String dp(int px) {
        if (px < 0) {
            return "-";
        }
        // The parser measured the manifest's dimensions at the system's
        // density; the compositor wants dp.
        float d = Resources.getSystem().getDisplayMetrics().density;
        return Integer.toString((int) (px / (d > 0 ? d : 1f) + 0.5f));
    }

    private static String ratio(float r) {
        return r > 0f ? Float.toString(r) : "-";
    }

    private static final String UNSPECIFIED = "unspecified";

    /** {@code requested} (a SCREEN_ORIENTATION value) in sysd's words. */
    private static String orientation(int requested) {
        return ActivityInfo.isFixedOrientationPortrait(requested) ? "portrait"
                : ActivityInfo.isFixedOrientationLandscape(requested) ? "landscape" : UNSPECIFIED;
    }

    /**
     * The window attributes of {@code r} for sysd's {@code activity}
     * reply: resizeable, minimum width and height in dp, the orientation it
     * asks for now, target SDK, minimum and maximum aspect ratio.
     */
    private static String windowAttributes(ActivityRecord r) {
        ActivityInfo info = r.info;
        boolean resizeable = ActivityInfo.isResizeableMode(info.resizeMode);
        ActivityInfo.WindowLayout l = info.windowLayout;
        int sdk = info.applicationInfo != null ? info.applicationInfo.targetSdkVersion : 0;
        return (resizeable ? "1" : "0") + " " + dp(l != null ? l.minWidth : -1) + " "
                + dp(l != null ? l.minHeight : -1) + " " + orientation(r.requestedOrientation) + " " + sdk
                + " "
                + ratio(info.getMinAspectRatio()) + " " + ratio(info.getMaxAspectRatio());
    }

    /** Whether {@code r} keeps the size it opened with (ADR 0293). */
    private static boolean holdsSize(ActivityRecord r) {
        return SizeHold.wanted(ActivityInfo.isResizeableMode(r.info.resizeMode),
                !orientation(r.requestedOrientation).equals(UNSPECIFIED),
                r.info.supportsSizeChanges, r.info.getRealConfigChanged());
    }

    /** {@code r} was given its {@link ActivityRecord#override}. */
    private static void heldConfiguration(ActivityRecord r) {
        if (holdsSize(r)) {
            HELD_CONFIG.put(r.token, r.override);
        } else {
            HELD_CONFIG.remove(r.token);
        }
    }

    /** The override configuration {@code activity} keeps, or null. */
    static Configuration heldConfiguration(IBinder activity) {
        return activity != null ? HELD_CONFIG.get(activity) : null;
    }

    private static ActivityWindowInfo windowInfo(TaskConfig task) {
        ActivityWindowInfo w = new ActivityWindowInfo();
        if (task != null) {
            w.set(false /* isEmbedded */, task.bounds, task.bounds);
        }
        return w;
    }

    @Override
    public void onTaskDisplay(ProcessRun run, Control.DisplaySpec display) {
        // The process configuration follows with the window's
        // configuration (sysd sends the display first).
    }

    /**
     * The window's configuration changed: its activities are brought to it,
     * each when it is visible and no other transition is under way.
     */
    @Override
    public void onTaskConfig(ProcessRun run, TaskConfig task) {
        configurationChanged(run.key.packageName);
        synchronized (this) {
            // The process gets it together with the activity it follows, so
            // that the two never disagree; a stopped one gets it only when
            // it starts again, and the process at once.
            ActivityRecord last = lastLaunched(run.pid);
            ActivityLife.State state = last != null ? last.life.state() : null;
            if (last == null || state == ActivityLife.State.STOPPING
                    || state == ActivityLife.State.STOPPED
                    || last.configuration
                            == mConfigurations.getOrDefault(run.key.packageName, 0)) {
                follow(run.pid);
            }
        }
    }

    /** sysd answered that {@code run} has no task window: its launch goes on. */
    @Override
    public void onNoTaskWindow(ProcessRun run) {
        reconcile(run.key.packageName);
    }

    private void configurationChanged(String packageName) {
        synchronized (this) {
            mConfigurations.merge(packageName, 1, Integer::sum);
        }
        reconcile(packageName);
    }

    /**
     * The package set its own locales (ADR 0139): its process and running
     * activities get the configuration with them, as Android's
     * PackageConfigurationUpdater commits them. A process without an
     * activity gets them with its next activity or process.
     */
    public void onAppLocalesChanged(String packageName) {
        configurationChanged(packageName);
    }

    /**
     * The configuration of the process {@code pid} now, as Android's
     * WindowProcessController has it: that of the window of the activity
     * launched last in it that is not destroyed and whose window is there,
     * whichever window changes; without one, the primary monitor's. With the
     * lock held.
     */
    private Given processConfiguration(ProcessKey key, int pid) {
        return processConfiguration(key, pid, null, null);
    }

    /** The same, with {@code task} as what the window of {@code r} reported last. */
    private Given processConfiguration(ProcessKey key, int pid, ActivityRecord r,
            TaskConfig task) {
        ActivityRecord last = lastLaunched(pid);
        if (last == null) {
            return new Given(LocaleManagerService.processConfiguration(
                    mControl.displayFor((ProcessKey) null), null, key.packageName), null, null);
        }
        ProcessRun window = last.run();
        TaskConfig of = last == r ? task : mControl.taskConfig(window);
        return new Given(LocaleManagerService.processConfiguration(mControl.displayFor(window),
                of, key.packageName), window,
                LocaleManagerService.overrideConfiguration(of, key.packageName));
    }

    /** The activity whose window the process {@code pid} follows, or null. */
    private ActivityRecord lastLaunched(int pid) {
        ActivityRecord last = null;
        for (ActivityRecord r : mActivities.values()) {
            if (r.pid == pid && r.launch > (last != null ? last.launch : 0)
                    && mWindows.has(pid, r.window)) {
                last = r;
            }
        }
        return last;
    }

    /** {@link #follow(ProcessKey, int, IApplicationThread)} for a process with activities. */
    private void follow(int pid) {
        for (ActivityRecord r : mActivities.values()) {
            if (r.app != null && r.pid == pid) {
                follow(r.process, pid, r.app);
                return;
            }
        }
    }

    /**
     * Gives the process {@code pid} its configuration when that is another
     * than the one it has. With the lock held.
     */
    private void follow(ProcessKey key, int pid, IApplicationThread app) {
        follow(key, pid, app, null, null);
    }

    /** The same, with {@code task} as what the window of {@code r} reported last. */
    private void follow(ProcessKey key, int pid, IApplicationThread app, ActivityRecord r,
            TaskConfig task) {
        Given last = PROCESS_CONFIG.get(pid);
        if (last == null) {
            // The process ended.
            return;
        }
        Given now = processConfiguration(key, pid, r, task);
        if (last.process.diff(now.process) == 0) {
            // The same sizes, maybe of a later report or of another window.
            PROCESS_CONFIG.put(pid, new Given(last.process, now.window, now.override));
            return;
        }
        PROCESS_CONFIG.put(pid, now);
        ClientTransaction t = new ClientTransaction(app);
        t.addTransactionItem(new ConfigurationChangeItem(now.process,
                Context.DEVICE_ID_DEFAULT));
        try {
            app.scheduleTransaction(t);
        } catch (RemoteException e) {
            // The process is gone; processDied follows.
        }
    }

    /**
     * The configuration a process starts with: its first window's, or the
     * primary monitor's when it starts without one.
     */
    synchronized Configuration bindConfiguration(ProcessKey key, int pid, boolean window) {
        Given given = window
                ? new Given(LocaleManagerService.processConfiguration(mControl.displayFor(key),
                        mControl.taskConfig(key), key.packageName), null, null)
                : processConfiguration(key, pid);
        PROCESS_CONFIG.put(pid, given);
        return given.process;
    }

    /** Brings a process, with or without activities, to its configuration. */
    synchronized void updateProcessConfiguration(ProcessKey key, int pid,
            IApplicationThread app) {
        follow(key, pid, app);
    }

    /** What the process {@code pid} was given last; null when it has none. */
    static Given givenConfiguration(int pid) {
        return PROCESS_CONFIG.get(pid);
    }
}
