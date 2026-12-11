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
import android.app.servertransaction.NewIntentItem;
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
        /** What it is started with. */
        final Intent intent;
        /** Where a result goes (startActivityForResult), or null. */
        ActivityRecord resultTo;
        String resultWho;
        int requestCode = -1;
        /** Its launch is being prepared or was sent; with the service's lock held. */
        boolean launching;
        /** Results for this activity, delivered when it resumes. */
        final List<ResultInfo> results = new ArrayList<>();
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
        }

        Configuration merged() {
            Configuration c = new Configuration(global);
            c.updateFrom(override);
            return c;
        }
    }

    /** The activities that were launched and not destroyed, by token. */
    private final Map<IBinder, ActivityRecord> mActivities = new HashMap<>();
    /** The back stacks; with {@code this} held. */
    private final Tasks<ActivityRecord> mTasks = new Tasks<>();
    /** The processes whose last activity is gone and whose window closes, by pid. */
    private final Set<Integer> mEmptied = new HashSet<>();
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
            r.resultTo = result;
            r.resultWho = resultWho;
            r.requestCode = requestCode;
            return startOne(r, source.component.getPackageName());
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot start " + Links.describe(intent), e);
            return ActivityManager.START_CANCELED;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /**
     * Starts {@code r} as its launch mode and its intent's flags say
     * ({@link Tasks#reuse}): an activity that is there already gets the
     * intent in onNewIntent, or a new one is created; those above a reused
     * one finish. Answers as startActivity.
     */
    private int startOne(ActivityRecord r, String referrer) throws RemoteException {
        Tasks.Reuse<ActivityRecord> reuse;
        ActivityRecord top;
        synchronized (this) {
            String pkg = r.component.getPackageName();
            top = mTasks.top(pkg, r.pid);
            reuse = mTasks.reuse(pkg, r.pid, r.component.getClassName(), r.info.launchMode,
                    r.intent.getFlags());
            for (ActivityRecord c : reuse.cleared) {
                if (c.resultTo != null && c.requestCode >= 0) {
                    c.resultTo.results.add(new ResultInfo(c.resultWho, c.requestCode,
                            android.app.Activity.RESULT_CANCELED, null));
                }
            }
            if (reuse.activity != null) {
                reuse.activity.newIntents.add(new ReferrerIntent(r.intent, referrer));
                if (r.resultTo != null && r.requestCode >= 0) {
                    // An activity that was there has no result for the caller.
                    r.resultTo.results.add(new ResultInfo(r.resultWho, r.requestCode,
                            android.app.Activity.RESULT_CANCELED, null));
                }
            }
        }
        if (reuse.activity == null) {
            // What is below cleared activities is not resumed: nothing pauses.
            start(List.of(r), false, reuse.cleared.isEmpty());
            destroy(reuse.cleared);
            return ActivityManager.START_SUCCESS;
        }
        Slog.i(TAG, "new intent for " + r.component.flattenToShortString());
        if (top != reuse.activity && reuse.cleared.isEmpty()) {
            pause(top);
        }
        destroy(reuse.cleared);
        show(reuse.activity);
        return top == reuse.activity ? ActivityManager.START_DELIVERED_TO_TOP
                : ActivityManager.START_TASK_TO_FRONT;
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
                Slog.w(TAG, "startActivities " + Links.describe(intents[i]) + " from "
                        + callingPackage
                        + ": not started");
                return ActivityManager.START_INTENT_NOT_RESOLVED;
            }
        }
        boolean clear = (intents[0].getFlags() & Intent.FLAG_ACTIVITY_CLEAR_TASK) != 0;
        long ident = Binder.clearCallingIdentity();
        try {
            if (windowless(source.pid)) {
                int last = intents.length - 1;
                return mOtherApps.start(callingPackage,
                        record(targets[last], intents[last], source).intent);
            }
            List<ActivityRecord> cleared = List.of();
            if (clear) {
                synchronized (this) {
                    ActivityRecord top = mTasks.top(source.component.getPackageName(),
                            source.pid);
                    cleared = top != null ? mTasks.finishTask(top) : cleared;
                }
            }
            List<ActivityRecord> stack = new ArrayList<>();
            for (int i = 0; i < intents.length; i++) {
                stack.add(record(targets[i], intents[i], source));
            }
            start(stack, false, true);
            destroy(cleared);
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot start " + Links.describe(intents[intents.length - 1]), e);
            return ActivityManager.START_CANCELED;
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
     * task: the activity on top until now pauses (with {@code pauseTop},
     * when it is the one the user sees), the new top one is launched and
     * resumed. The ones between are created when the user goes
     * back to them, as Android creates the lower activities of a started
     * stack.
     */
    private void start(List<ActivityRecord> stack, boolean fromLauncher, boolean pauseTop)
            throws RemoteException {
        ActivityRecord paused = null;
        synchronized (this) {
            for (ActivityRecord r : stack) {
                ActivityRecord top = mTasks.push(r.component.getPackageName(), r.pid, r,
                        r.component.getClassName(), r.info.taskAffinity, fromLauncher);
                if (r == stack.get(0)) {
                    paused = top;
                }
            }
        }
        if (paused != null && pauseTop) {
            pause(paused);
        }
        launch(stack.get(stack.size() - 1));
    }

    /** Pauses {@code p}, which another activity starts over. */
    private void pause(ActivityRecord p) throws RemoteException {
        ClientTransaction t = new ClientTransaction(p.app);
        t.addTransactionItem(new PauseActivityItem(p.token, false /* finished */,
                true /* userLeaving */, false /* dontReport */, false /* autoEnteringPip */));
        p.life.send(() -> p.app.scheduleTransaction(t));
    }

    /**
     * Whether the process lost its window with its last activity (one that
     * is slow in onDestroy can still start another): an activity then
     * needs a new process, as for a pending intent.
     */
    private synchronized boolean windowless(int pid) {
        return mEmptied.contains(pid);
    }

    private synchronized boolean isTop(ActivityRecord r) {
        return mTasks.isTop(r);
    }

    /**
     * {@code r} came to the top of its task: it is created when it was not
     * yet (startActivities), else resumed with the results and new intents
     * it waits for.
     */
    private void show(ActivityRecord r) throws RemoteException {
        if (!r.life.launched()) {
            launch(r);
            return;
        }
        // Nothing when it finished meanwhile.
        r.life.send(() -> {
            if (!isTop(r)) {
                // Another activity started over it: it waits for its turn.
                return;
            }
            ClientTransaction t = new ClientTransaction(r.app);
            List<ResultInfo> results;
            List<ReferrerIntent> intents;
            synchronized (this) {
                results = List.copyOf(r.results);
                r.results.clear();
                intents = List.copyOf(r.newIntents);
                r.newIntents.clear();
            }
            if (!results.isEmpty()) {
                t.addTransactionItem(new ActivityResultItem(r.token, results));
            }
            if (!intents.isEmpty()) {
                t.addTransactionItem(new NewIntentItem(r.token, intents, true /* resume */));
            }
            t.addTransactionItem(new ResumeActivityItem(r.token, false /* isForward */,
                    false /* shouldSendCompatFakeFocus */));
            r.app.scheduleTransaction(t);
        });
    }

    /**
     * {@code r} finishes: it is destroyed, its result goes to the activity
     * it belongs to (startActivityForResult), and when it was on top, the
     * one below it resumes. Without one below, the window closes.
     */
    void finish(ActivityRecord r, int resultCode, Intent resultData) throws RemoteException {
        ActivityRecord next;
        synchronized (this) {
            next = mTasks.finish(r);
            if (r.resultTo != null && r.requestCode >= 0 && r.life.alive()) {
                r.resultTo.results.add(new ResultInfo(r.resultWho, r.requestCode, resultCode,
                        resultData));
            }
        }
        destroy(List.of(r));
        if (next != null) {
            show(next);
        }
    }

    /** {@code r}'s whole task finishes, without results (finishAndRemoveTask). */
    void finishTask(ActivityRecord r) throws RemoteException {
        List<ActivityRecord> all;
        synchronized (this) {
            all = mTasks.finishTask(r);
        }
        destroy(all);
    }

    /** {@code r} and those of its affinity below it finish, without results. */
    void finishAffinity(ActivityRecord r) throws RemoteException {
        List<ActivityRecord> all;
        ActivityRecord next;
        synchronized (this) {
            boolean top = mTasks.isTop(r);
            all = mTasks.finishAffinity(r);
            next = top ? mTasks.top(r.component.getPackageName(), r.pid) : null;
        }
        destroy(all);
        if (next != null) {
            show(next);
        }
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
     * Moves {@code r}'s task to the back: sysd minimizes its window. The
     * activities stay as they are; that a minimized one is paused and
     * stopped comes with the window's state (docs/plan/quality-debt.md).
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
            r.life.destroyed();
            mActivities.remove(r.token);
            mProcessConfig.remove(r.app.asBinder());
        }
        mEmptied.remove(pid);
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

    /** The app destroyed {@code r}. */
    void removed(ActivityRecord r) {
        synchronized (this) {
            mActivities.remove(r.token);
            mTasks.remove(r);
        }
        closeIfEmpty(r.component.getPackageName(), r.pid, false);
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

    /**
     * Asks the app to destroy the finishing activities {@code all} of one
     * process; one that was never created is forgotten.
     */
    private void destroy(List<ActivityRecord> all) throws RemoteException {
        for (ActivityRecord r : all) {
            ClientTransaction t = new ClientTransaction(r.app);
            t.addTransactionItem(new DestroyActivityItem(r.token, true /* finishing */));
            Slog.i(TAG, "finishing " + r.component.flattenToShortString());
            if (!r.life.finish(() -> r.app.scheduleTransaction(t))) {
                removed(r);
            }
        }
        if (!all.isEmpty()) {
            ActivityRecord r = all.get(0);
            String packageName = r.component.getPackageName();
            synchronized (this) {
                if (mTasks.running(packageName, r.pid)) {
                    return;
                }
            }
            mTimer.schedule(() -> closeIfEmpty(packageName, r.pid, true), DESTROY_WAIT_MS,
                    TimeUnit.MILLISECONDS);
        }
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
        start(List.of(new ActivityRecord(info, intent, pid, uid, app)), true, true);
    }

    /**
     * Starts {@code info} with a pending intent's {@code intent} (ADR 0104)
     * or a link's (ADR 0199) in its package's attached process, as the
     * own-package startActivity does: the activity on top of the process's task, if any, pauses and
     * is resumed again when the new one finishes.
     */
    public void startPending(IApplicationThread app, ActivityInfo info, int pid, int uid,
            Intent intent) throws RemoteException {
        Intent launched = new Intent(intent)
                .setComponent(new ComponentName(info.packageName, info.name))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        startOne(new ActivityRecord(info, launched, pid, uid, app), null /* referrer */);
    }

    /**
     * Creates {@code r}, which is in its task: resumed when it is on top at
     * that time, else paused below the one that started over it.
     */
    private void launch(ActivityRecord r) throws RemoteException {
        ActivityInfo info = r.info;
        IApplicationThread app = r.app;
        synchronized (this) {
            if (r.launching) {
                // Under way on another thread, which resumes it if it is on top.
                return;
            }
            r.launching = true;
        }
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
        LaunchActivityItem launch = new LaunchActivityItem(r.token, r.intent,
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
        Slog.i(TAG, "launching " + r.component.flattenToShortString() + " in pid " + r.pid
                + (task != null ? " in a " + task.screenWidthDp + "x" + task.screenHeightDp
                        + " dp window" : " without a task window"));
        // The launch goes out before any configuration change of this
        // activity: a change that came in while the launch was prepared
        // would otherwise reach the app before it has the activity.
        boolean launched = r.life.launch(() -> {
            ClientTransaction t = new ClientTransaction(app);
            t.addTransactionItem(launch);
            t.addTransactionItem(isTop(r) ? resume : new PauseActivityItem(r.token));
            app.scheduleTransaction(t);
        });
        if (!launched) {
            // It finished while its launch was prepared.
            synchronized (this) {
                mActivities.remove(r.token);
            }
            return;
        }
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
        boolean more;
        synchronized (this) {
            more = !r.newIntents.isEmpty();
        }
        if (more) {
            // A start reused it while its launch was under way.
            show(r);
        }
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
