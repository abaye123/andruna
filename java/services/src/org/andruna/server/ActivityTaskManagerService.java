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
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ConfigurationInfo;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.MergedConfiguration;
import android.util.Slog;
import android.view.Display;
import android.window.ActivityWindowInfo;
import android.window.SizeConfigurationBuckets;

import com.android.internal.content.ReferrerIntent;

import org.andruna.server.gen.UnsupportedIActivityTaskManager;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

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
 * <p>Implemented: getActivityClientController, startActivity for the
 * Storage Access Framework's pickers ({@link Pickers}) and for activities of
 * the caller's own package (resolved by component or intent filter; the
 * new one goes on top of the task ({@link Tasks}), and the one below it is
 * resumed, with the result, when it finishes). When the last activity of a
 * process finished, sysd closes its window and the process goes on without
 * one. An implicit intent no installed app handles goes to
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
    /**
     * How long the last activity may take to be destroyed before its window
     * closes anyway. Until then another activity can still take the window.
     */
    private static final long DESTROY_WAIT_MS = 800;
    /**
     * How long the activities may take in all when the user closes the
     * window; sysd ends the process after 3 s without an answer.
     */
    private static final long CLOSE_WAIT_MS = 2000;

    /** The task in sysd's lines: a package has one window (ADR 0088). */
    private static final int WINDOW_TASK = 1;

    /** One activity: its token is the Binder the app knows it by. */
    public static final class ActivityRecord {
        public final IBinder token = new Binder();
        public final ComponentName component;
        public final ActivityInfo info;
        public final int pid;
        public final int uid;
        public final IApplicationThread app;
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
        /** What the activity has: its process's global configuration and its override. */
        Configuration global;
        Configuration override;
        /** The size buckets the app reported (reportSizeConfigurations). */
        SizeConfigurationBuckets buckets;
        /** What it is started with. */
        final Intent intent;
        /** Where a result goes (startActivityForResult), or null. */
        ActivityRecord resultTo;
        String resultWho;
        int requestCode = -1;
        /** Results for this activity, delivered when it resumes. */
        final List<ResultInfo> results = new ArrayList<>();
        /** The addresses its intent and its results grant it, given with their delivery. */
        final List<UriGrants.Needed> grants = new ArrayList<>();
        /** Intents of starts that reuse it (onNewIntent), delivered when it resumes. */
        final List<ReferrerIntent> newIntents = new ArrayList<>();
        /** The orientation the activity asked for (setRequestedOrientation), else its manifest's. */
        int requestedOrientation;
        /** The task description the activity set (title, icon, colors), or null. */
        ActivityManager.TaskDescription taskDescription;

        ActivityRecord(ActivityInfo info, Intent intent, int pid, int uid,
                IApplicationThread app) {
            this.component = new ComponentName(info.packageName, info.name);
            this.info = info;
            this.intent = intent;
            this.pid = pid;
            this.uid = uid;
            this.app = app;
            this.requestedOrientation = info.screenOrientation;
            this.opaque = Translucency.opaque(info);
        }

        Configuration merged() {
            Configuration c = new Configuration(global);
            c.updateFrom(override);
            return c;
        }
    }

    /** The activities that are not destroyed, by token. */
    private final Map<IBinder, ActivityRecord> mActivities = new HashMap<>();
    /** The back stacks; with {@code this} held. */
    private final Tasks<ActivityRecord> mTasks = new Tasks<>();
    /** The window attributes sysd got last for each process's window, by pid. */
    private final Map<Integer, String> mWindowAttributes = new HashMap<>();
    /** The processes whose last activity is gone and whose window closes, by pid. */
    private final Set<Integer> mEmptied = new HashSet<>();
    /** The processes whose window the user closed, by pid. */
    private final Set<Integer> mClosing = new HashSet<>();
    /**
     * Counts the configurations of each package: up with each change of its
     * window's configuration and of its languages. An activity with an
     * older number is brought to the new one, whenever the change came.
     */
    private final Map<String, Integer> mConfigurations = new HashMap<>();
    private final AppSide mApp = new AppSide();
    private final Lifecycle<ActivityRecord> mLifecycle = new Lifecycle<>(mApp);
    /** Closes windows whose last activity takes long to be destroyed. */
    private final ScheduledExecutorService mTimer = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "activity-tasks");
                t.setDaemon(true);
                return t;
            });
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
    private UriGrants mUriGrants;
    private PermissionRequests mPermissionRequests;
    private ConfirmCredential mConfirmCredential;
    private Packages mPackages;
    private OtherApps mOtherApps;
    private EmptyProcesses mEmptyProcesses;

    /** Starts another package's activity, starting its process when needed. */
    interface OtherApps {
        int start(String creator, Intent intent);
    }

    /** Hears that a process has no activity left and loses its window. */
    interface EmptyProcesses {
        void activitiesGone(String packageName, int pid);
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

    /** Keeps the processes whose last activity finished (the activity manager). */
    void setEmptyProcesses(EmptyProcesses processes) {
        mEmptyProcesses = processes;
    }

    /** Keeps the addresses intents grant to the activities they start (ADR 0196). */
    void setUriGrants(UriGrants grants) {
        mUriGrants = grants;
    }

    /**
     * {@code r} gets the addresses its intent, sent by {@code uid}, grants
     * when it is launched; a SecurityException when the sender may not
     * grant one.
     */
    private ActivityRecord granted(ActivityRecord r, int uid) {
        UriGrants.Needed n = mUriGrants.needed(uid, r.component.getPackageName(), r.intent);
        if (n != null) {
            r.grants.add(n);
        }
        return r;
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
        if (source != null && closing(source.pid)) {
            // The user closed the app: it does not come back on its own.
            return ActivityManager.START_ABORTED;
        }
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
            Slog.w(TAG, "startActivity " + Links.describe(intent) + " from " + callingPackage
                    + ": not started");
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        ActivityRecord result = resultTo != null && requestCode >= 0 ? record(resultTo) : null;
        long ident = Binder.clearCallingIdentity();
        try {
            // As ActivityTaskSupervisor does within one task: the current
            // activity pauses, then the new one is launched and resumed.
            ActivityRecord r = record(target, intent, source);
            if (windowless(source.pid)) {
                return mOtherApps.start(callingPackage, r.intent);
            }
            granted(r, uid);
            r.resultTo = result;
            r.resultWho = resultWho;
            r.requestCode = requestCode;
            return startOne(r, source.component.getPackageName());
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Starts {@code r} as its launch mode and its intent's flags say
     * ({@link Tasks#reuse}): an activity that is there already gets the
     * intent in onNewIntent, or {@code r} is created; those above a reused
     * one finish. Answers as startActivity. {@code referrer} is the package
     * the intent comes from, or null.
     */
    private int startOne(ActivityRecord r, String referrer) {
        String pkg = r.component.getPackageName();
        int answer = ActivityManager.START_SUCCESS;
        synchronized (this) {
            ActivityRecord top = mTasks.top(pkg, r.pid);
            Tasks.Reuse<ActivityRecord> reuse = mTasks.reuse(pkg, r.pid,
                    r.component.getClassName(), r.info.launchMode, r.intent.getFlags());
            reuse.cleared.forEach(ActivityTaskManagerService::cancelResult);
            finishAll(reuse.cleared);
            if (reuse.activity == null) {
                start(List.of(r), false);
            } else {
                // An activity that was there has no result for the caller.
                cancelResult(r);
                reuse.activity.newIntents.add(new ReferrerIntent(r.intent, referrer));
                reuse.activity.grants.addAll(r.grants);
                answer = top == reuse.activity ? ActivityManager.START_DELIVERED_TO_TOP
                        : ActivityManager.START_TASK_TO_FRONT;
                Slog.i(TAG, "new intent for " + r.component.flattenToShortString());
                reconcile(reuse.activity);
            }
        }
        return answer;
    }

    /** The activity that waits for {@code r}'s result, if any, gets RESULT_CANCELED. */
    private static void cancelResult(ActivityRecord r) {
        if (r.resultTo != null && r.requestCode >= 0) {
            r.resultTo.results.add(new ResultInfo(r.resultWho, r.requestCode,
                    android.app.Activity.RESULT_CANCELED, null));
        }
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
                ActivityRecord waits = resultTo != null && requestCode >= 0 ? record(resultTo)
                        : null;
                if (UriHandoff.addAccount(this, choice, new BrokerCodec.Caller(uid,
                        source.component.getPackageName()), source,
                        waits != null && waits.uid == uid ? waits : null, resultWho,
                        requestCode)) {
                    return ActivityManager.START_SUCCESS;
                }
                // From before the handler opens: it may take the focus
                // before sysd answers.
                Lifecycle.Handoff handoff = new Lifecycle.Handoff();
                synchronized (this) {
                    source.handoff = handoff;
                }
                try {
                    UriHandoff.open(new BrokerCodec.Caller(uid,
                            source.component.getPackageName()), choice.uri);
                    opened(source, handoff);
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
                deliverResult(result, resultWho, requestCode,
                        android.app.Activity.RESULT_CANCELED, null);
            }
            return ActivityManager.START_SUCCESS;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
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
                Slog.w(TAG, "startActivities " + Links.describe(intents[i]) + " from "
                        + callingPackage
                        + ": not started");
                return ActivityManager.START_INTENT_NOT_RESOLVED;
            }
        }
        if (closing(source.pid)) {
            return ActivityManager.START_ABORTED;
        }
        boolean clear = (intents[0].getFlags() & Intent.FLAG_ACTIVITY_CLEAR_TASK) != 0;
        long ident = Binder.clearCallingIdentity();
        try {
            if (windowless(source.pid)) {
                int last = intents.length - 1;
                return mOtherApps.start(callingPackage,
                        record(targets[last], intents[last], source).intent);
            }
            List<ActivityRecord> stack = new ArrayList<>();
            for (int i = 0; i < intents.length; i++) {
                stack.add(granted(record(targets[i], intents[i], source), uid));
            }
            synchronized (this) {
                ActivityRecord top = clear ? mTasks.top(source.component.getPackageName(),
                        source.pid) : null;
                if (top != null) {
                    finishAll(mTasks.finishTask(top));
                }
                start(stack, false);
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return ActivityManager.START_SUCCESS;
    }

    /**
     * The calling app's activity a start comes from: {@code resultTo} when
     * it is one of the caller's, else the one on top of the caller's task,
     * else one that is finishing.
     */
    private synchronized ActivityRecord sourceOf(IApplicationThread caller, IBinder resultTo,
            int uid) {
        ActivityRecord r = resultTo != null ? mActivities.get(resultTo) : null;
        if (r != null && r.uid == uid) {
            return r;
        }
        for (ActivityRecord a : mActivities.values()) {
            if (a.uid == uid && a.app.asBinder() == caller.asBinder()) {
                ActivityRecord top = mTasks.top(a.component.getPackageName(), a.pid);
                return top != null ? top : a;
            }
        }
        return null;
    }

    /** A new activity {@code info} in the process of {@code source}. */
    private static ActivityRecord record(ActivityInfo info, Intent intent,
            ActivityRecord source) {
        return new ActivityRecord(info, new Intent(intent).setComponent(
                new ComponentName(info.packageName, info.name)), source.pid, source.uid,
                source.app);
    }

    /**
     * Puts {@code stack} (bottom to top, of one process) on the process's
     * task: the activity on top until now pauses, the new top one is
     * launched and resumed. The ones between are created when the user goes
     * back to them, as Android creates the lower activities of a started
     * stack.
     */
    private void start(List<ActivityRecord> stack, boolean fromLauncher) {
        ActivityRecord first = stack.get(0);
        synchronized (this) {
            for (ActivityRecord r : stack) {
                mActivities.put(r.token, r);
                mTasks.push(r.component.getPackageName(), r.pid, r,
                        r.component.getClassName(), r.info.taskAffinity, fromLauncher);
            }
        }
        reconcile(first.component.getPackageName(), first.pid);
    }

    /**
     * Brings the activities of the process {@code pid} of
     * {@code packageName} to the states they should have now
     * ({@link Lifecycle}): called after every change of what they follow
     * from. Nothing for a process without activities.
     */
    private void reconcile(String packageName, int pid) {
        boolean gone;
        long ident = Binder.clearCallingIdentity();
        try {
            synchronized (this) {
                if (mTasks.stack(packageName, pid).isEmpty()) {
                    return;
                }
                long now = SystemClock.uptimeMillis();
                long next = mLifecycle.reconcile(() -> mTasks.stack(packageName, pid),
                        mControl.windowState(packageName), mClosing.contains(pid), now);
                if (next != ActivityLife.NEVER) {
                    mTimer.schedule(() -> reconcile(packageName, pid), next - now,
                            TimeUnit.MILLISECONDS);
                }
                gone = mTasks.stack(packageName, pid).isEmpty();
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        if (gone) {
            closeIfEmpty(packageName, pid, false);
        }
    }

    /** {@link #reconcile} for every process with activities of {@code packageName}. */
    private void reconcile(String packageName) {
        Set<Integer> pids = new HashSet<>();
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.component.getPackageName().equals(packageName)) {
                    pids.add(r.pid);
                }
            }
        }
        for (int pid : pids) {
            reconcile(packageName, pid);
        }
    }

    private void reconcile(ActivityRecord r) {
        reconcile(r.component.getPackageName(), r.pid);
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
            return r.holds > 0 || (r.handoff != null && r.handoff.holds());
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

        private List<ResultInfo> takeResults(ActivityRecord r) {
            if (r.results.isEmpty()) {
                return null;
            }
            giveGrants(r);
            List<ResultInfo> l = List.copyOf(r.results);
            r.results.clear();
            return l;
        }

        private List<ReferrerIntent> takeNewIntents(ActivityRecord r) {
            if (r.newIntents.isEmpty()) {
                return null;
            }
            giveGrants(r);
            List<ReferrerIntent> l = List.copyOf(r.newIntents);
            r.newIntents.clear();
            return l;
        }

        /** The results and new intents that {@code r} waits for, in Android's order. */
        private List<ClientTransactionItem> takeWaiting(ActivityRecord r) {
            List<ClientTransactionItem> items = new ArrayList<>();
            List<ResultInfo> results = takeResults(r);
            if (results != null) {
                items.add(new ActivityResultItem(r.token, results));
            }
            List<ReferrerIntent> intents = takeNewIntents(r);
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

        /** What the window of {@code r}'s process should have now. */
        private String wantedAttributes(ActivityRecord r) {
            ActivityRecord a = mLifecycle.shaping(
                    mTasks.stack(r.component.getPackageName(), r.pid));
            return windowAttributes(a != null ? a : r);
        }

        private void askWindow(ActivityRecord r, String attributes) {
            mWindowAttributes.put(r.pid, attributes);
            Control.reply("activity " + r.component.getPackageName() + " " + attributes);
        }

        @Override
        public long prepare(ActivityRecord r, long now) {
            // The window takes the activity's attributes first, so the
            // activity starts with its window's configuration. One that
            // comes back asks only when another one changed them.
            boolean created = r.life.state() != ActivityLife.State.INITIALIZING;
            String packageName = r.component.getPackageName();
            if (r.prepareUntil == 0) {
                String wanted = wantedAttributes(r);
                if (created && wanted.equals(mWindowAttributes.get(r.pid))) {
                    return 0;
                }
                r.configsSeen = mControl.taskConfigCount(packageName);
                r.prepareUntil = now + TASK_CONFIG_WAIT_MS;
                askWindow(r, wanted);
                return r.prepareUntil;
            }
            if (mControl.taskConfigCount(packageName) == r.configsSeen && now < r.prepareUntil) {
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
            if (wanted.equals(mWindowAttributes.get(r.pid))) {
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
            TaskConfig task = mControl.taskConfig(packageName);
            Configuration global = LocaleManagerService.globalConfiguration(
                    mControl.displayFor(packageName), packageName);
            Configuration override = LocaleManagerService.overrideConfiguration(task,
                    packageName);
            r.global = global;
            r.override = override;
            mProcessConfig.put(r.app.asBinder(), global);
            giveGrants(r);
            LaunchActivityItem launch = new LaunchActivityItem(r.token, r.intent,
                    System.identityHashCode(r), r.info, global, override,
                    0 /* deviceId */, null /* referrer */, null /* voiceInteractor */,
                    ActivityManager.PROCESS_STATE_TOP, r.state, r.persistentState,
                    takeResults(r), takeNewIntents(r),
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
            List<ClientTransactionItem> items = takeWaiting(r);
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
            return send(r, new StopActivityItem(r.token));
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
            List<ClientTransactionItem> items = takeWaiting(r);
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
            r.configuration = latest;
            TaskConfig task = mControl.taskConfig(packageName);
            Configuration global = LocaleManagerService.globalConfiguration(
                    mControl.displayFor(packageName), packageName);
            Configuration override = LocaleManagerService.overrideConfiguration(task,
                    packageName);
            Configuration last = r.merged();
            Configuration now = new Configuration(global);
            now.updateFrom(override);
            int decision = ConfigChanges.decide(last, now, r.info, r.buckets);
            int changes = ConfigChanges.changes(last, now, r.buckets);
            Configuration processLast = mProcessConfig.get(r.app.asBinder());
            if (processLast == null || processLast.diff(global) != 0) {
                // The monitor changed: the process gets its new global
                // configuration first, as WindowProcessController does.
                send(r, new ConfigurationChangeItem(global, Context.DEVICE_ID_DEFAULT));
                mProcessConfig.put(r.app.asBinder(), global);
            }
            if (decision == ConfigChanges.NONE) {
                return false;
            }
            boolean relaunch = decision == ConfigChanges.RELAUNCH;
            boolean sent;
            if (relaunch) {
                // An activity that shows keeps its window until the new
                // instance draws.
                boolean preserve = r.life.state() != ActivityLife.State.STOPPED;
                sent = send(r, new ActivityRelaunchItem(r.token,
                        resume ? takeResults(r) : null,
                        resume ? takeNewIntents(r) : null, changes,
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
            Slog.i(TAG, r.component.flattenToShortString() + ": "
                    + ConfigChanges.name(decision) + " for "
                    + Configuration.configurationDiffToString(changes)
                    + (task != null ? " (" + task.screenWidthDp + "x" + task.screenHeightDp
                            + " dp)" : ""));
            Control.reply("configured " + packageName + " "
                    + r.component.flattenToShortString() + " " + ConfigChanges.name(decision)
                    + " " + Integer.toHexString(changes));
            return relaunch;
        }
    }

    /**
     * Whether the process lost its window with its last activity (one that
     * is slow in onDestroy can still start another): an activity then
     * needs a new process, as for a pending intent.
     */
    private synchronized boolean windowless(int pid) {
        return mEmptied.contains(pid);
    }

    /** Whether the user closed the process's window. */
    private synchronized boolean closing(int pid) {
        return mClosing.contains(pid);
    }

    /**
     * {@code r} finishes: its result goes to the activity it belongs to
     * (startActivityForResult), and when it was on top, the one below it
     * resumes before {@code r} is destroyed. Without one below, the window
     * closes.
     */
    void finish(ActivityRecord r, int resultCode, Intent resultData) {
        UriGrants.Needed grants = r.resultTo == null ? null
                : mUriGrants.needed(r.uid, r.resultTo.component.getPackageName(), resultData);
        synchronized (this) {
            mTasks.finish(r);
            if (r.resultTo != null && r.requestCode >= 0 && r.life.alive()) {
                r.resultTo.results.add(new ResultInfo(r.resultWho, r.requestCode, resultCode,
                        resultData));
                if (grants != null) {
                    r.resultTo.grants.add(grants);
                }
            }
            finishAll(List.of(r));
        }
        reconcile(r);
    }

    /** {@code r}'s whole task finishes, without results (finishAndRemoveTask). */
    void finishTask(ActivityRecord r) {
        synchronized (this) {
            finishAll(mTasks.finishTask(r));
        }
        reconcile(r);
    }

    /** {@code r} and those of its affinity below it finish, without results. */
    void finishAffinity(ActivityRecord r) {
        synchronized (this) {
            finishAll(mTasks.finishAffinity(r));
        }
        reconcile(r);
    }

    /**
     * Marks the activities {@code all} of one process, which its task says
     * finish. When none is left, the window closes once they are destroyed,
     * or after {@link #DESTROY_WAIT_MS}. With the lock held.
     */
    private void finishAll(List<ActivityRecord> all) {
        for (ActivityRecord r : all) {
            r.life.finish();
        }
        if (all.isEmpty()) {
            return;
        }
        String packageName = all.get(0).component.getPackageName();
        int pid = all.get(0).pid;
        if (!mTasks.running(packageName, pid)) {
            mTimer.schedule(() -> closeIfEmpty(packageName, pid, true),
                    mClosing.contains(pid) ? CLOSE_WAIT_MS : DESTROY_WAIT_MS,
                    TimeUnit.MILLISECONDS);
        }
    }

    /** {@code r}, which is resumed or waits for it, gets a result. */
    void deliverResult(ActivityRecord r, String who, int requestCode, int resultCode,
            Intent data) {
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
        List<ActivityRecord> stack = mTasks.stack(r.component.getPackageName(), r.pid);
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
     * Moves {@code r}'s task to the back: sysd minimizes its window, and
     * the window's state stops the activities.
     */
    void toBack(ActivityRecord r) {
        Slog.i(TAG, "task of " + r.component.flattenToShortString() + " to the back");
        Control.reply("task-to-back " + r.component.getPackageName() + " " + WINDOW_TASK);
    }

    /**
     * Closes the window of a process that has no activity left: when the
     * last one was destroyed, or ({@code late}) when one is still not after
     * {@link #DESTROY_WAIT_MS}.
     */
    private void closeIfEmpty(String packageName, int pid, boolean late) {
        synchronized (this) {
            // A late check finds nothing when all were destroyed in time
            // (the window is closed) or the process ended.
            if (mTasks.running(packageName, pid) || mEmptied.contains(pid)
                    || late != mTasks.finishing(packageName, pid)) {
                return;
            }
            mEmptied.add(pid);
        }
        Slog.i(TAG, "process " + pid + " of " + packageName + " has no activity left");
        // The process counts as one without a window before sysd hears of
        // it: an activity started from now on gets a new process.
        if (mEmptyProcesses != null) {
            mEmptyProcesses.activitiesGone(packageName, pid);
        }
        Control.reply("task-empty " + packageName + " " + WINDOW_TASK + " " + pid);
    }

    /** The process {@code pid} ended: its activities are gone. */
    synchronized void processDied(int pid) {
        for (ActivityRecord r : mTasks.processDied(pid)) {
            r.life.finish();
            r.life.destroyed();
            mActivities.remove(r.token);
            mProcessConfig.remove(r.app.asBinder());
            mUriGrants.end(r.token);
        }
        mEmptied.remove(pid);
        mClosing.remove(pid);
        mWindowAttributes.remove(pid);
    }

    /**
     * The user closed {@code packageName}'s window (sysd hid it): its
     * activities finish, each through onPause, onStop and onDestroy. sysd
     * hears {@code task-empty} when they are done, after
     * {@link #CLOSE_WAIT_MS} at the latest, and ends the process.
     */
    @Override
    public void onCloseRequest(String packageName) {
        Set<Integer> pids = new HashSet<>();
        synchronized (this) {
            for (ActivityRecord r : new ArrayList<>(mActivities.values())) {
                if (r.component.getPackageName().equals(packageName)
                        && !mEmptied.contains(r.pid) && mClosing.add(r.pid)) {
                    pids.add(r.pid);
                    ActivityRecord top = mTasks.top(packageName, r.pid);
                    if (top != null) {
                        finishAll(mTasks.finishTask(top));
                    }
                }
            }
        }
        Slog.i(TAG, "the window of " + packageName + " closes");
        for (int pid : pids) {
            reconcile(packageName, pid);
        }
    }

    /** Windows shows {@code packageName}'s window as {@code state} now. */
    @Override
    public void onWindowState(String packageName, Lifecycle.Window state) {
        synchronized (this) {
            for (ActivityRecord r : mActivities.values()) {
                if (r.handoff != null && r.component.getPackageName().equals(packageName)) {
                    r.handoff.window(state);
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

    /** The app destroyed {@code r}, which finished. */
    void destroyed(ActivityRecord r) {
        String packageName = r.component.getPackageName();
        boolean empty;
        synchronized (this) {
            forget(r);
            empty = mTasks.stack(packageName, r.pid).isEmpty();
        }
        if (empty) {
            closeIfEmpty(packageName, r.pid, false);
        } else {
            reconcile(packageName, r.pid);
        }
    }

    /** {@code r} is no more; with the lock held. */
    private void forget(ActivityRecord r) {
        r.life.destroyed();
        mActivities.remove(r.token);
        mTasks.remove(r);
        // Only now: a stopped activity, and one whose instance was released,
        // keeps its addresses.
        mUriGrants.end(r.token);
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
                case INITIALIZING:
                    if (!mTasks.isTop(a)) {
                        continue;
                    }
                    st = ActivityManager.PROCESS_STATE_TOP;
                    break;
                case STARTED_LAUNCH:
                case RESUMING:
                case RESUMED:
                    st = ActivityManager.PROCESS_STATE_TOP;
                    break;
                case PAUSING:
                case PAUSED:
                case STOPPING:
                case FINISHING:
                    st = ActivityManager.PROCESS_STATE_IMPORTANT_FOREGROUND;
                    break;
                case STOPPED:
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
    public void launch(IApplicationThread app, ActivityInfo info, int pid, int uid) {
        Intent intent = new Intent(Intent.ACTION_MAIN)
                .addCategory(Intent.CATEGORY_LAUNCHER)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        start(List.of(new ActivityRecord(info, intent, pid, uid, app)), true);
    }

    /**
     * Starts {@code info} with a pending intent's {@code intent} (ADR 0104)
     * or a link's (ADR 0199) in its package's attached process, as the
     * own-package startActivity does ({@link #startOne}). False when the
     * process cannot show it: the user closed its window.
     * {@code grants} are the addresses the intent gives it, or null.
     */
    boolean startPending(IApplicationThread app, ActivityInfo info, int pid, int uid,
            Intent intent, UriGrants.Needed grants) {
        if (closing(pid)) {
            return false;
        }
        Intent launched = new Intent(intent)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        ActivityRecord r = new ActivityRecord(info, launched, pid, uid, app);
        if (grants != null) {
            r.grants.add(grants);
        }
        startOne(r, null /* referrer */);
        return true;
    }

    @Override
    public void onTaskDisplay(String packageName, Control.DisplaySpec display) {
        // The process configuration follows with the window's
        // configuration (sysd sends the display first).
    }

    /**
     * The window's configuration changed: its activities are brought to it,
     * each when it is visible and no other transition is under way.
     */
    @Override
    public void onTaskConfig(String packageName, TaskConfig task) {
        configurationChanged(packageName);
    }

    /** sysd answered that the package has no task window: its launch goes on. */
    @Override
    public void onNoTaskWindow(String packageName) {
        reconcile(packageName);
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

    /** Gives a process, with or without activities, its new global configuration. */
    void updateProcessConfiguration(IApplicationThread app, Configuration global) {
        ClientTransaction t = new ClientTransaction(app);
        t.addTransactionItem(new ConfigurationChangeItem(global, Context.DEVICE_ID_DEFAULT));
        synchronized (this) {
            // Only of a process that has activities: the entry goes with them.
            mProcessConfig.replace(app.asBinder(), global);
        }
        try {
            app.scheduleTransaction(t);
        } catch (RemoteException e) {
            // The process is gone.
        }
    }
}
