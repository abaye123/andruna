package org.andruna.server;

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
import android.app.servertransaction.ConfigurationChangeItem;
import android.app.servertransaction.DestroyActivityItem;
import android.app.servertransaction.LaunchActivityItem;
import android.app.servertransaction.PauseActivityItem;
import android.app.servertransaction.ResumeActivityItem;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ConfigurationInfo;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.MergedConfiguration;
import android.util.Slog;
import android.view.Display;
import android.window.ActivityWindowInfo;
import android.window.SizeConfigurationBuckets;

import org.andruna.server.gen.UnsupportedIActivityTaskManager;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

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
 * <p>Implemented: getActivityClientController, startActivity for the
 * Storage Access Framework's pickers ({@link Pickers}) and for activities of
 * the caller's own package (resolved by component or intent filter; the
 * caller's activity pauses and is resumed, with the result, when the new
 * one finishes). An implicit intent no installed app handles goes to
 * Windows' handler for its URI's scheme ({@link UriHandoff}, ADR 0160);
 * one another app's exported activity handles starts that activity. Other
 * intents of startActivity are not started yet: the caller gets
 * {@code START_INTENT_NOT_RESOLVED} (ActivityNotFoundException) and the
 * call is counted. The activity of an app sysd started is launched when
 * the process attaches ({@link ActivityManagerService}). Other methods:
 * Android's unsupported path.
 */
public final class ActivityTaskManagerService extends UnsupportedIActivityTaskManager
        implements Control.TaskListener {
    public static final String NAME = "activity_task";
    private static final String TAG = "AndrunaActivityTask";
    /** How long a launch waits for sysd's answer with the window's configuration. */
    private static final long TASK_CONFIG_WAIT_MS = 2000;

    /** One activity: its token is the Binder the app knows it by. */
    public static final class ActivityRecord {
        public final IBinder token = new Binder();
        public final ComponentName component;
        public final ActivityInfo info;
        public final int pid;
        public final int uid;
        public final IApplicationThread app;
        /**
         * Its state, and the order of what is sent to it: configuration
         * changes and results go only to an activity that was launched and
         * is not finishing. A configuration that arrives before the launch
         * is caught up after it.
         */
        final ActivityLife life = new ActivityLife();
        /** What the activity has: its process's global configuration and its override. */
        Configuration global;
        Configuration override;
        /** The size buckets the app reported (reportSizeConfigurations). */
        SizeConfigurationBuckets buckets;
        /** The activity that started this one and was paused for it. */
        ActivityRecord source;
        /** Where a result goes (startActivityForResult), or null. */
        ActivityRecord resultTo;
        String resultWho;
        int requestCode = -1;
        /** The orientation the activity asked for (setRequestedOrientation), else its manifest's. */
        int requestedOrientation;
        /** The task description the activity set (title, icon, colors), or null. */
        ActivityManager.TaskDescription taskDescription;
        /**
         * The activities below this one that startActivities asked for and
         * that are not created yet, the nearest last: going back creates
         * them, as Android creates the lower activities of a started stack.
         */
        java.util.ArrayDeque<Pending> below = new java.util.ArrayDeque<>();

        ActivityRecord(ComponentName component, ActivityInfo info, int pid, int uid,
                IApplicationThread app) {
            this.component = component;
            this.info = info;
            this.pid = pid;
            this.uid = uid;
            this.app = app;
            this.requestedOrientation = info.screenOrientation;
        }

        Configuration merged() {
            Configuration c = new Configuration(global);
            c.updateFrom(override);
            return c;
        }
    }

    /** An activity of a started stack that is not created yet. */
    static final class Pending {
        final ActivityInfo info;
        final Intent intent;

        Pending(ActivityInfo info, Intent intent) {
            this.info = info;
            this.intent = intent;
        }
    }

    private final Map<IBinder, ActivityRecord> mActivities = new HashMap<>();
    /** The latest task description of each package's task, by package. */
    private final Map<String, ActivityManager.TaskDescription> mTaskDescriptions =
            new HashMap<>();
    /** The task windows' title bar colors, to sysd (ADR 0166). */
    private final CaptionColors mCaptions = new CaptionColors(Control::reply);
    /** The global configuration each app process has, by its thread. */
    private final Map<IBinder, Configuration> mProcessConfig = new HashMap<>();
    private final ActivityClientController mClient;
    private final Coverage mCoverage;
    private final Control mControl;
    private Pickers mPickers;
    private PermissionRequests mPermissionRequests;
    private ConfirmCredential mConfirmCredential;
    private Packages mPackages;
    private OtherApps mOtherApps;

    /** Starts another package's activity, starting its process when needed. */
    interface OtherApps {
        int start(String creator, Intent intent);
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

    /** Starts other apps' activities for the URI handoff's choices (ADR 0160). */
    void setOtherApps(OtherApps apps) {
        mOtherApps = apps;
    }

    /** Answers the pickers' intents with sysd's file dialog. */
    void setPickers(Pickers pickers) {
        mPickers = pickers;
    }

    /** Answers requestPermissions with sysd's permission dialog (ADR 0134). */
    void setPermissionRequests(PermissionRequests requests) {
        mPermissionRequests = requests;
    }

    /** Answers KeyguardManager's credential confirmation with Windows Hello (ADR 0169). */
    void setConfirmCredential(ConfirmCredential confirm) {
        mConfirmCredential = confirm;
    }

    @Override
    public int startActivity(IApplicationThread caller, String callingPackage,
            String callingFeatureId, Intent intent, String resolvedType, IBinder resultTo,
            String resultWho, int requestCode, int flags, ProfilerInfo profilerInfo,
            Bundle options) {
        if (mPickers != null && Pickers.action(intent) != 0) {
            return mPickers.start(callingPackage, intent, resolvedType, resultTo, resultWho,
                    requestCode);
        }
        if (mPermissionRequests != null && PermissionRequests.matches(intent)) {
            return mPermissionRequests.start(callingPackage, intent, resultTo, resultWho,
                    requestCode);
        }
        int uid = Binder.getCallingUid();
        ActivityRecord source = caller != null ? sourceOf(caller, resultTo, uid) : null;
        if (mPermissionRequests != null && PermissionRequests.matchesAllFiles(intent)) {
            ActivityRecord result = resultTo != null && requestCode >= 0 ? record(resultTo)
                    : null;
            return mPermissionRequests.startAllFiles(callingPackage, intent, source,
                    result != null && result.uid == uid ? result : null, resultWho,
                    requestCode);
        }
        if (mConfirmCredential != null && ConfirmCredential.matches(intent)) {
            ActivityRecord result = resultTo != null && requestCode >= 0 ? record(resultTo)
                    : null;
            return mConfirmCredential.start(intent, source,
                    result != null && result.uid == uid ? result : null, resultWho,
                    requestCode);
        }
        ActivityInfo target = source != null && mPackages != null
                ? mPackages.resolveActivity(source.component.getPackageName(), intent) : null;
        if (target == null && mPackages != null) {
            String caller0 = source != null ? source.component.getPackageName() : callingPackage;
            UriHandoff.Choice choice = UriHandoff.choose(mPackages, caller0, uid, intent);
            if (choice != null) {
                return handOff(choice, callingPackage, uid, source, intent, resultTo, resultWho,
                        requestCode);
            }
        }
        if (target == null) {
            // Activities of other packages (another app's process, a chooser)
            // are not started yet.
            Missing.count(uid, NAME + ".startActivity");
            Slog.w(TAG, "startActivity " + intent + " from " + callingPackage + ": not started");
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        ActivityRecord result = resultTo != null && requestCode >= 0 ? record(resultTo) : null;
        long ident = Binder.clearCallingIdentity();
        try {
            // As ActivityTaskSupervisor does within one task: the current
            // activity pauses, then the new one is launched and resumed.
            ClientTransaction pause = new ClientTransaction(source.app);
            pause.addTransactionItem(new PauseActivityItem(source.token, false /* finished */,
                    true /* userLeaving */, false /* dontReport */, false /* autoEnteringPip */));
            source.app.scheduleTransaction(pause);
            Intent launched = new Intent(intent);
            launched.setComponent(new ComponentName(target.packageName, target.name));
            launch(source.app, target, source.pid, source.uid, launched, source,
                    result, resultWho, requestCode);
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot start " + intent, e);
            return ActivityManager.START_CANCELED;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return ActivityManager.START_SUCCESS;
    }

    /**
     * Carries out the URI handoff's choice (ADR 0160) for the caller's
     * activity {@code source}: only while the caller is in the foreground,
     * as Android lets only visible apps start activities. Windows' handler
     * and other apps start in tasks of their own, so a result the caller
     * asked for is RESULT_CANCELED at once, as Android answers a start into
     * a new task.
     */
    private int handOff(UriHandoff.Choice choice, String callingPackage, int uid,
            ActivityRecord source, Intent intent, IBinder resultTo, String resultWho,
            int requestCode) {
        int state = source != null ? activityProcessState(source.pid) : -1;
        if (state != ActivityManager.PROCESS_STATE_TOP
                && state != ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND) {
            // Android blocks background activity starts the same way: no
            // exception, nothing started.
            Slog.w(TAG, "startActivity " + intent.getAction() + " from " + callingPackage
                    + " in the background: not started");
            return ActivityManager.START_ABORTED;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            if (choice.app != null) {
                ActivityInfo a = choice.app;
                if (a.permission != null && Permissions.check(a.permission, uid)
                        != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    return ActivityManager.START_PERMISSION_DENIED;
                }
                if (a.packageName.equals(source.component.getPackageName())) {
                    // The caller's own activity: as for an explicit start.
                    return ActivityManager.START_INTENT_NOT_RESOLVED;
                }
                if (mOtherApps == null) {
                    return ActivityManager.START_INTENT_NOT_RESOLVED;
                }
                int r = mOtherApps.start(callingPackage, new Intent(intent)
                        .setComponent(new ComponentName(a.packageName, a.name))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
                if (r != ActivityManager.START_SUCCESS) {
                    return r;
                }
                Slog.i(TAG, intent.getAction() + " from " + callingPackage + " started "
                        + a.packageName + "/" + a.name);
            } else {
                try {
                    UriHandoff.open(new BrokerCodec.Caller(uid,
                            source.component.getPackageName()), choice.uri);
                } catch (java.io.FileNotFoundException | IllegalArgumentException e) {
                    Slog.w(TAG, "startActivity " + intent.getAction() + " from " + callingPackage
                            + ": Windows has no handler: " + e.getMessage());
                    return ActivityManager.START_INTENT_NOT_RESOLVED;
                } catch (SecurityException e) {
                    Slog.w(TAG, "startActivity " + intent.getAction() + " from " + callingPackage
                            + ": " + e.getMessage());
                    return ActivityManager.START_ABORTED;
                } catch (java.io.IOException | RuntimeException e) {
                    Slog.w(TAG, "startActivity " + intent.getAction() + " from " + callingPackage
                            + ": sysd did not open it: " + e.getMessage());
                    return ActivityManager.START_ABORTED;
                }
                Slog.i(TAG, intent.getAction() + " from " + callingPackage + ": "
                        + android.net.Uri.parse(choice.uri).getScheme() + " handed to "
                        + choice.handler);
            }
            ActivityRecord result = resultTo != null && requestCode >= 0 ? record(resultTo)
                    : null;
            if (result != null && result.uid == uid) {
                ClientTransaction t = new ClientTransaction(result.app);
                t.addTransactionItem(new ActivityResultItem(result.token, java.util.List.of(
                        new ResultInfo(resultWho, requestCode,
                                android.app.Activity.RESULT_CANCELED, null))));
                result.life.send(() -> result.app.scheduleTransaction(t));
            }
            return ActivityManager.START_SUCCESS;
        } catch (RemoteException e) {
            return ActivityManager.START_SUCCESS;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Starts a stack of the caller's own activities (TaskStackBuilder): the
     * last intent's activity is launched and resumed; the ones before it
     * are created when the user goes back to them. With
     * FLAG_ACTIVITY_CLEAR_TASK on the first intent, the caller's other
     * activities are finished, as clearing the task does. Activities of
     * other packages are not started (as startActivity).
     */
    @Override
    public int startActivities(IApplicationThread caller, String callingPackage,
            String callingFeatureId, Intent[] intents, String[] resolvedTypes, IBinder resultTo,
            Bundle options, int userId) {
        int uid = Binder.getCallingUid();
        if (intents == null || intents.length == 0) {
            throw new IllegalArgumentException("intents is empty");
        }
        ActivityRecord source = caller != null ? sourceOf(caller, resultTo, uid) : null;
        ActivityInfo[] targets = new ActivityInfo[intents.length];
        for (int i = 0; i < intents.length; i++) {
            targets[i] = source != null && mPackages != null && intents[i] != null
                    ? mPackages.resolveActivity(source.component.getPackageName(), intents[i])
                    : null;
            if (targets[i] == null) {
                Missing.count(uid, NAME + ".startActivities");
                Slog.w(TAG, "startActivities " + intents[i] + " from " + callingPackage
                        + ": not started");
                return ActivityManager.START_INTENT_NOT_RESOLVED;
            }
        }
        boolean clear = (intents[0].getFlags() & Intent.FLAG_ACTIVITY_CLEAR_TASK) != 0;
        java.util.List<ActivityRecord> cleared = new java.util.ArrayList<>();
        if (clear) {
            synchronized (this) {
                for (ActivityRecord a : mActivities.values()) {
                    if (a.uid == uid && a.app.asBinder() == source.app.asBinder()
                            && a.life.alive()) {
                        cleared.add(a);
                    }
                }
            }
        }
        long ident = Binder.clearCallingIdentity();
        try {
            if (!clear) {
                ClientTransaction pause = new ClientTransaction(source.app);
                pause.addTransactionItem(new PauseActivityItem(source.token,
                        false /* finished */, true /* userLeaving */, false /* dontReport */,
                        false /* autoEnteringPip */));
                source.app.scheduleTransaction(pause);
            }
            int top = intents.length - 1;
            Intent launched = new Intent(intents[top]).setComponent(
                    new ComponentName(targets[top].packageName, targets[top].name));
            ActivityRecord r = launch(source.app, targets[top], source.pid, source.uid, launched,
                    clear ? null : source, null, null, -1);
            for (int i = 0; i < top; i++) {
                r.below.addLast(new Pending(targets[i], new Intent(intents[i]).setComponent(
                        new ComponentName(targets[i].packageName, targets[i].name))));
            }
            for (ActivityRecord a : cleared) {
                destroy(a);
            }
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot start " + intents[intents.length - 1], e);
            return ActivityManager.START_CANCELED;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return ActivityManager.START_SUCCESS;
    }

    /**
     * The calling app's activity a start comes from: {@code resultTo} when
     * it is one of the caller's, else the caller's resumed activity.
     */
    private synchronized ActivityRecord sourceOf(IApplicationThread caller, IBinder resultTo,
            int uid) {
        ActivityRecord r = resultTo != null ? mActivities.get(resultTo) : null;
        if (r != null && r.uid == uid) {
            return r;
        }
        ActivityRecord any = null;
        for (ActivityRecord a : mActivities.values()) {
            if (a.uid == uid && a.app.asBinder() == caller.asBinder()) {
                if (ActivityLife.RESUMED.equals(a.life.state())) {
                    return a;
                }
                if (a.life.alive()) {
                    any = a;
                }
            }
        }
        return any;
    }

    /**
     * {@code r} finished: its result goes to the activity it belongs to
     * (startActivityForResult), and the activity it was started from is
     * resumed again.
     */
    void finished(ActivityRecord r, int resultCode, Intent resultData) throws RemoteException {
        Pending next = r.below.pollLast();
        if (next != null) {
            // The activity below was not created yet (startActivities): it
            // is created now, with the rest of the stack below it.
            ActivityRecord n = launch(r.app, next.info, r.pid, r.uid, next.intent, r.source,
                    null, null, -1);
            n.below.addAll(r.below);
            return;
        }
        ActivityRecord back = r.source;
        if (back == null) {
            return;
        }
        ClientTransaction t = new ClientTransaction(back.app);
        if (r.resultTo == back) {
            t.addTransactionItem(new ActivityResultItem(back.token, java.util.List.of(
                    new ResultInfo(r.resultWho, r.requestCode, resultCode, resultData))));
        }
        t.addTransactionItem(new ResumeActivityItem(back.token, false /* isForward */,
                false /* shouldSendCompatFakeFocus */));
        // Nothing when it finished meanwhile.
        back.life.send(() -> back.app.scheduleTransaction(t));
    }

    @Override
    public IActivityClientController getActivityClientController() {
        return mClient;
    }

    /** OpenGL ES 3.0: what ANGLE gives on Direct3D 11 (ADR 0029). */
    private static final int GL_ES_VERSION = 0x00030000;

    /**
     * The device's input hardware and its OpenGL ES version, from the
     * caller's configuration as Android's ActivityTaskManagerService answers
     * it: the task window's when the package has one, else the display's.
     */
    @Override
    public ConfigurationInfo getDeviceConfigurationInfo() {
        List<Control.Pkg> packages = mControl.packagesForUid(Binder.getCallingUid());
        String name = packages.isEmpty() ? null : packages.get(0).name;
        Configuration c = LocaleManagerService.globalConfiguration(mControl.displayFor(name),
                name);
        TaskConfig task = mControl.taskConfig(name);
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

    synchronized void remove(IBinder token) {
        mActivities.remove(token);
    }

    /**
     * {@code r} set its task description: kept for its package's task (one
     * task per package, ADR 0088), as Android keeps it on the task.
     */
    synchronized void setTaskDescription(ActivityRecord r, ActivityManager.TaskDescription td) {
        r.taskDescription = td;
        mTaskDescriptions.put(r.component.getPackageName(), td);
        // An activity in the background (paused or stopped below another)
        // does not color the title bar; the new top activity sets its
        // description while it is created, before it resumes.
        String state = r.life.state();
        if (!"paused".equals(state) && !"stopped".equals(state)
                && !ActivityLife.DESTROYED.equals(state)) {
            reportCaption(r);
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
        mCaptions.report(r.component.getPackageName(), color);
    }

    /** The task description of {@code packageName}'s task, or null. */
    public synchronized ActivityManager.TaskDescription taskDescription(String packageName) {
        return mTaskDescriptions.get(packageName);
    }

    /**
     * The process state of the app process {@code pid} from its activities,
     * as OomAdjuster ranks them: a resumed activity is the top app, a paused
     * one is visible (a finishing one too: it pauses first), stopped ones
     * leave a cached process; -1 without activities.
     */
    synchronized int activityProcessState(int pid) {
        int best = -1;
        for (ActivityRecord a : mActivities.values()) {
            if (a.pid != pid) {
                continue;
            }
            int st;
            switch (a.life.state()) {
                case "resumed":
                case "idle":
                case "launching":
                    st = ActivityManager.PROCESS_STATE_TOP;
                    break;
                case "paused":
                case "top-resumed-lost":
                case ActivityLife.FINISHING:
                    st = ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND;
                    break;
                case "stopped":
                    st = ActivityManager.PROCESS_STATE_CACHED_ACTIVITY;
                    break;
                default:
                    continue;
            }
            if (best < 0 || st < best) {
                best = st;
            }
        }
        return best;
    }

    /** Whether the process {@code pid} has an activity that is not destroyed. */
    synchronized boolean hasActivities(int pid) {
        for (ActivityRecord a : mActivities.values()) {
            if (a.pid == pid && !ActivityLife.DESTROYED.equals(a.life.state())) {
                return true;
            }
        }
        return false;
    }

    synchronized void setSizeBuckets(ActivityRecord r, SizeConfigurationBuckets buckets) {
        r.buckets = buckets;
    }

    /** Asks the app to destroy {@code r} (finishing). */
    void destroy(ActivityRecord r) throws RemoteException {
        ClientTransaction t = new ClientTransaction(r.app);
        t.addTransactionItem(new DestroyActivityItem(r.token, true /* finishing */));
        Slog.i(TAG, "finishing " + r.component.flattenToShortString());
        r.life.finish(() -> r.app.scheduleTransaction(t));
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

    /**
     * The window attributes of {@code info} for sysd's {@code activity}
     * reply: resizeable, minimum width and height in dp, orientation,
     * target SDK, minimum and maximum aspect ratio.
     */
    static String windowAttributes(ActivityInfo info) {
        boolean resizeable = ActivityInfo.isResizeableMode(info.resizeMode);
        ActivityInfo.WindowLayout l = info.windowLayout;
        String orientation = ActivityInfo.isFixedOrientationPortrait(info.screenOrientation)
                ? "portrait"
                : ActivityInfo.isFixedOrientationLandscape(info.screenOrientation)
                        ? "landscape" : "unspecified";
        int sdk = info.applicationInfo != null ? info.applicationInfo.targetSdkVersion : 0;
        return (resizeable ? "1" : "0") + " " + dp(l != null ? l.minWidth : -1) + " "
                + dp(l != null ? l.minHeight : -1) + " " + orientation + " " + sdk + " "
                + ratio(info.getMinAspectRatio()) + " " + ratio(info.getMaxAspectRatio());
    }

    private static ActivityWindowInfo windowInfo(TaskConfig task) {
        ActivityWindowInfo w = new ActivityWindowInfo();
        if (task != null) {
            w.set(false /* isEmbedded */, task.bounds, task.bounds);
        }
        return w;
    }

    /**
     * Launches {@code info} in the attached process {@code app} and asks
     * it to resume the activity.
     */
    public void launch(IApplicationThread app, ActivityInfo info, int pid, int uid)
            throws RemoteException {
        Intent intent = new Intent(Intent.ACTION_MAIN)
                .addCategory(Intent.CATEGORY_LAUNCHER)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        launch(app, info, pid, uid, intent, null, null, null, -1);
    }

    /**
     * Starts {@code info} with a pending intent's {@code intent} (ADR 0104)
     * in its package's attached process, as the own-package startActivity
     * does: the process's resumed activity, if any, pauses and is the new
     * activity's source (resumed again when it finishes).
     */
    public void startPending(IApplicationThread app, ActivityInfo info, int pid, int uid,
            Intent intent) throws RemoteException {
        ActivityRecord source = null;
        synchronized (this) {
            for (ActivityRecord a : mActivities.values()) {
                if (a.app.asBinder() == app.asBinder()
                        && ActivityLife.RESUMED.equals(a.life.state())) {
                    source = a;
                    break;
                }
            }
        }
        if (source != null) {
            ClientTransaction pause = new ClientTransaction(source.app);
            pause.addTransactionItem(new PauseActivityItem(source.token, false /* finished */,
                    true /* userLeaving */, false /* dontReport */, false /* autoEnteringPip */));
            source.app.scheduleTransaction(pause);
        }
        Intent launched = new Intent(intent)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        launch(app, info, pid, uid, launched, source, null, null, -1);
    }

    /**
     * Launches {@code info} with {@code intent}; {@code source} is the
     * activity it was started from (paused for it), {@code resultTo} the
     * one its result goes to. A process attaching for a pending intent's
     * activity (ADR 0104) gets that intent through {@code intent}.
     */
    ActivityRecord launch(IApplicationThread app, ActivityInfo info, int pid, int uid,
            Intent intent, ActivityRecord source, ActivityRecord resultTo, String resultWho,
            int requestCode) throws RemoteException {
        ComponentName cn = new ComponentName(info.packageName, info.name);
        ActivityRecord r = new ActivityRecord(cn, info, pid, uid, app);
        r.source = source;
        r.resultTo = resultTo;
        r.resultWho = resultWho;
        r.requestCode = requestCode;
        // The window takes the activity's attributes first, so the activity
        // starts with its window's configuration.
        int seen = mControl.taskConfigCount(info.packageName);
        Control.reply("activity " + info.packageName + " " + windowAttributes(info));
        TaskConfig task = mControl.awaitTaskConfig(info.packageName, seen, TASK_CONFIG_WAIT_MS);
        Configuration global = LocaleManagerService.globalConfiguration(
                mControl.displayFor(info.packageName), info.packageName);
        Configuration override = LocaleManagerService.overrideConfiguration(task,
                info.packageName);
        r.global = global;
        r.override = override;
        synchronized (this) {
            mActivities.put(r.token, r);
            mProcessConfig.put(app.asBinder(), global);
        }
        LaunchActivityItem launch = new LaunchActivityItem(r.token, intent,
                System.identityHashCode(r), info, global, override,
                0 /* deviceId */, null /* referrer */, null /* voiceInteractor */,
                ActivityManager.PROCESS_STATE_TOP, null /* state */, null /* persistentState */,
                null /* pendingResults */, null /* pendingNewIntents */,
                null /* sceneTransitionInfo */, true /* isForward */, null /* profilerInfo */,
                new Binder() /* assistToken */, mClient, new Binder() /* shareableActivityToken */,
                false /* launchedFromBubble */, null /* taskFragmentToken */,
                new Binder() /* initialCallerInfoAccessToken */, windowInfo(task),
                Display.DEFAULT_DISPLAY);
        ResumeActivityItem resume = new ResumeActivityItem(r.token, true /* isForward */,
                false /* shouldSendCompatFakeFocus */);
        ClientTransaction t = new ClientTransaction(app);
        t.addTransactionItem(launch);
        t.addTransactionItem(resume);
        Slog.i(TAG, "launching " + cn.flattenToShortString() + " in pid " + pid
                + (task != null ? " in a " + task.screenWidthDp + "x" + task.screenHeightDp
                        + " dp window" : " without a task window"));
        // The launch goes out before any configuration change of this
        // activity: a change that came in while the launch was prepared
        // would otherwise reach the app before it has the activity.
        r.life.launch(() -> app.scheduleTransaction(t));
        // A window configuration that arrived after the one the launch
        // carries (sysd sends a second one right after its answer, or the
        // window resized while the app started) was skipped by onTaskConfig.
        if (task != null) {
            TaskConfig latest = mControl.taskConfig(info.packageName);
            if (latest != null && latest != task) {
                deliver(r, LocaleManagerService.globalConfiguration(
                        mControl.displayFor(info.packageName), info.packageName),
                        LocaleManagerService.overrideConfiguration(latest, info.packageName),
                        latest);
            }
        }
        return r;
    }

    @Override
    public void onTaskDisplay(String packageName, Control.DisplaySpec display) {
        // The process configuration follows with the window's
        // configuration (sysd sends the display first).
    }

    @Override
    public void onTaskConfig(String packageName, TaskConfig task) {
        List<ActivityRecord> records = new ArrayList<>();
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.component.getPackageName().equals(packageName) && r.global != null
                        && r.life.alive()) {
                    records.add(r);
                }
            }
        }
        if (records.isEmpty()) {
            return;
        }
        Configuration global = LocaleManagerService.globalConfiguration(
                mControl.displayFor(packageName), packageName);
        Configuration override = LocaleManagerService.overrideConfiguration(task, packageName);
        long ident = Binder.clearCallingIdentity();
        try {
            for (ActivityRecord r : records) {
                deliver(r, global, override, task);
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * The package set its own locales (ADR 0139): its process and running
     * activities get the configuration with them, as Android's
     * PackageConfigurationUpdater commits them. A process without an
     * activity gets them with its next activity or process.
     */
    public void onAppLocalesChanged(String packageName) {
        TaskConfig task = mControl.taskConfig(packageName);
        if (task != null) {
            onTaskConfig(packageName, task);
        }
    }

    /**
     * Brings {@code r} to its window's new configuration; nothing before its
     * launch transaction went out (the launch catches up), nor after its
     * destruction did: the app ends with an error for a relaunch of an
     * activity it does not have.
     */
    private void deliver(ActivityRecord r, Configuration global, Configuration override,
            TaskConfig task) {
        r.life.send(() -> deliverLaunched(r, global, override, task));
    }

    private void deliverLaunched(ActivityRecord r, Configuration global, Configuration override,
            TaskConfig task) {
        Configuration last;
        Configuration processLast;
        synchronized (this) {
            last = r.merged();
            processLast = mProcessConfig.get(r.app.asBinder());
        }
        Configuration now = new Configuration(global);
        now.updateFrom(override);
        int decision = ConfigChanges.decide(last, now, r.info, r.buckets);
        int changes = ConfigChanges.changes(last, now, r.buckets);
        try {
            if (processLast == null || processLast.diff(global) != 0) {
                // The monitor changed: the process gets its new global
                // configuration first, as WindowProcessController does.
                ClientTransaction pt = new ClientTransaction(r.app);
                pt.addTransactionItem(new ConfigurationChangeItem(global,
                        Context.DEVICE_ID_DEFAULT));
                r.app.scheduleTransaction(pt);
                synchronized (this) {
                    mProcessConfig.put(r.app.asBinder(), global);
                }
            }
            if (decision == ConfigChanges.NONE) {
                return;
            }
            ClientTransaction t = new ClientTransaction(r.app);
            if (decision == ConfigChanges.RELAUNCH) {
                t.addTransactionItem(new ActivityRelaunchItem(r.token, null /* pendingResults */,
                        null /* pendingNewIntents */, changes,
                        new MergedConfiguration(global, override), true /* preserveWindow */,
                        windowInfo(task), Display.DEFAULT_DISPLAY));
                String state = r.life.state();
                t.addTransactionItem(ActivityLife.RESUMED.equals(state) || "idle".equals(state)
                        ? new ResumeActivityItem(r.token, true /* isForward */,
                                false /* shouldSendCompatFakeFocus */)
                        : new PauseActivityItem(r.token));
            } else {
                t.addTransactionItem(new ActivityConfigurationChangeItem(r.token, override,
                        windowInfo(task), Display.DEFAULT_DISPLAY));
            }
            r.app.scheduleTransaction(t);
            synchronized (this) {
                r.global = global;
                r.override = override;
            }
            Slog.i(TAG, r.component.flattenToShortString() + ": "
                    + ConfigChanges.name(decision) + " for "
                    + Configuration.configurationDiffToString(changes) + " ("
                    + task.screenWidthDp + "x" + task.screenHeightDp + " dp)");
            Control.reply("configured " + r.component.getPackageName() + " "
                    + r.component.flattenToShortString() + " " + ConfigChanges.name(decision)
                    + " " + Integer.toHexString(changes));
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot deliver a configuration to "
                    + r.component.flattenToShortString(), e);
        }
    }
}
