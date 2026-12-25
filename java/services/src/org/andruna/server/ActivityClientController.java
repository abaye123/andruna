package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.HandoffActivityData;
import android.app.IActivityClientController;
import android.app.IRequestFinishCallback;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;
import android.view.Display;
import android.window.SizeConfigurationBuckets;

import com.android.internal.policy.IKeyguardDismissCallback;

import org.andruna.server.gen.UnsupportedIActivityClientController;

/**
 * The activities' reports to the system (ActivityClient in the app): the
 * lifecycle states they reached. A resumed activity is reported to sysd
 * ({@code @andruna resumed <package> <component> <pid>}).
 *
 * <p>Implemented: activityIdle, activityResumed, activityTopResumedStateLost,
 * activityPaused, activityStopped (with the saved state), activityDestroyed,
 * activityRelaunched, activityLocalRelaunch, releaseActivityInstance,
 * convertToTranslucent, convertFromTranslucent, willActivityBeVisible
 * ({@link Lifecycle}),
 * finishActivity, finishActivityAffinity, navigateUpTo, shouldUpRecreateTask,
 * onBackPressed,
 * moveActivityTaskToBack, getTaskForActivity, isTopOfTask ({@link Tasks}),
 * getCallingActivity, getCallingPackage (who gets the result),
 * getLaunchedFromUid, getLaunchedFromPackage (told only to the same app),
 * reportSizeConfigurations, getDisplayId, setTaskDescription (kept; its
 * colors color the Windows title bar, ADR 0166), setRequestedOrientation and
 * getRequestedOrientation (the window letterboxes the activity),
 * dismissKeyguard (there is none).
 * Other methods: Android's
 * unsupported path.
 */
public final class ActivityClientController extends UnsupportedIActivityClientController {
    private static final String TAG = "AndrunaActivityClient";
    private final ActivityTaskManagerService mAtm;
    private final Coverage mCoverage;

    ActivityClientController(ActivityTaskManagerService atm) {
        mAtm = atm;
        mCoverage = new Coverage("activity_task.client", getClass(),
                IActivityClientController.Stub.class);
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

    /** The caller's own activity, or null (a token of another app). */
    private ActivityTaskManagerService.ActivityRecord own(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = mAtm.record(token);
        if (r == null || r.uid != Binder.getCallingUid()) {
            return null;
        }
        return r;
    }

    @Override
    public void activityIdle(IBinder token, Configuration config, boolean stopProfiling) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            mAtm.idle(r);
        }
    }

    @Override
    public void activityResumed(IBinder token, boolean handleSplashScreenExit) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return;
        }
        Control.reply("resumed " + r.run().process().words() + " "
                + r.component.flattenToShortString());
        // The title bar follows the resumed activity's colors (ADR 0166).
        mAtm.reportCaption(r);
        // One that finished in onCreate or onResume reports it too.
        mAtm.reported(r, ActivityLife.State.RESUMED);
    }

    /** The app lost the top resumed state; the next one does not wait for it. */
    @Override
    public void activityTopResumedStateLost(IBinder token) {
    }

    @Override
    public void activityPaused(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            mAtm.reported(r, ActivityLife.State.PAUSED);
        }
    }

    @Override
    public void activityStopped(IBinder token, Bundle state, PersistableBundle persistentState,
            HandoffActivityData handoffActivityData, CharSequence description) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            mAtm.stopped(r, state, persistentState);
        }
    }

    @Override
    public void activityDestroyed(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            Slog.i(TAG, r.component.flattenToShortString() + " destroyed");
            mAtm.destroyed(r);
        }
    }

    @Override
    public void activityRelaunched(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            Slog.i(TAG, r.component.flattenToShortString() + " relaunched");
            mAtm.relaunched(r);
        }
    }

    /**
     * The activity recreates itself ({@code Activity.recreate}): the app
     * does it on its own and ends in the state it had, so there is nothing
     * to wait for.
     */
    @Override
    public void activityLocalRelaunch(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            Slog.i(TAG, r.component.flattenToShortString() + " recreates itself");
        }
    }

    /** {@code Activity.releaseInstance}: for a stopped activity with its state saved. */
    @Override
    public boolean releaseActivityInstance(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.releaseInstance(r);
    }

    @Override
    public boolean convertFromTranslucent(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.setOpaque(r, true);
    }

    @Override
    public boolean convertToTranslucent(IBinder token, Bundle options) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.setOpaque(r, false);
    }

    @Override
    public boolean willActivityBeVisible(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.willBeVisible(r);
    }

    /**
     * The activity finishes: it is destroyed (the app's transaction executor
     * takes it through onPause and onStop first), as ActivityRecord.finishIfPossible
     * does; the activity that asked for a result gets it, and the one below
     * it resumes. With {@code finishTask} (finishAndRemoveTask from the
     * root, FINISH_TASK_WITH_ACTIVITY from any) the whole task finishes.
     */
    @Override
    public boolean finishActivity(IBinder token, int resultCode, Intent resultData,
            int finishTask) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return false;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            if (finishTask == Activity.FINISH_TASK_WITH_ACTIVITY
                    || (finishTask == Activity.FINISH_TASK_WITH_ROOT_ACTIVITY
                            && mAtm.isRoot(r))) {
                mAtm.finishTask(r);
            } else {
                mAtm.finish(r, resultCode, resultData);
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return true;
    }

    /**
     * Up ({@code Activity.navigateUpTo}): finishes down to the parent in
     * the task and gives it the intent, or finishes the activity alone when
     * the parent is not there ({@link ActivityTaskManagerService#navigateUpTo}).
     */
    @Override
    public boolean navigateUpTo(IBinder token, Intent destIntent, String resolvedType,
            int resultCode, Intent resultData) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || destIntent == null) {
            return false;
        }
        if (destIntent.hasFileDescriptors()
                || (resultData != null && resultData.hasFileDescriptors())) {
            throw new IllegalArgumentException("File descriptors passed in Intent");
        }
        long ident = Binder.clearCallingIdentity();
        try {
            return mAtm.navigateUpTo(r, destIntent, resolvedType, resultCode, resultData);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /** Whether Up needs a new task: by the affinity of the activity's task. */
    @Override
    public boolean shouldUpRecreateTask(IBinder token, String destAffinity) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.shouldUpRecreateTask(r, destAffinity);
    }

    @Override
    public boolean finishActivityAffinity(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return false;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            mAtm.finishAffinity(r);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return true;
    }

    /**
     * Back, which the activity did not handle: the app's first screen goes
     * to the back with its task, any other activity is asked to finish.
     */
    @Override
    public void onBackPressed(IBinder token, IRequestFinishCallback callback) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || !r.life.alive()) {
            return;
        }
        if (mAtm.back(r) == Tasks.Back.TASK_TO_BACK) {
            mAtm.toBack(r);
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            callback.requestFinish();
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot finish " + r.component.flattenToShortString(), e);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    @Override
    public boolean moveActivityTaskToBack(IBinder token, boolean nonRoot) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || !r.life.alive() || (!nonRoot && !mAtm.isRoot(r))) {
            return false;
        }
        mAtm.toBack(r);
        return true;
    }

    /** The activity that gets this one's result; null without one. */
    @Override
    public ComponentName getCallingActivity(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        ActivityTaskManagerService.ActivityRecord to = r != null ? r.resultTo : null;
        return to != null ? to.component : null;
    }

    @Override
    public String getCallingPackage(IBinder token) {
        ComponentName c = getCallingActivity(token);
        return c != null ? c.getPackageName() : null;
    }

    /**
     * Who started the activity. As on Android, another app is named only
     * when it shares its identity, which Andruna does not carry.
     */
    @Override
    public int getLaunchedFromUid(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && r.launchedFromUid == r.uid ? r.launchedFromUid : Process.INVALID_UID;
    }

    @Override
    public String getLaunchedFromPackage(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && r.launchedFromUid == r.uid ? r.launchedFromPackage : null;
    }

    @Override
    public int getTaskForActivity(IBinder token, boolean onlyRoot) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || (onlyRoot && !mAtm.isRoot(r))) {
            return Tasks.INVALID_TASK;
        }
        return mAtm.taskId(r);
    }

    @Override
    public boolean isTopOfTask(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null && mAtm.isTopOfTask(r);
    }

    @Override
    public void reportSizeConfigurations(IBinder token, SizeConfigurationBuckets sizeConfigurations) {
        // The size buckets of the activity's resources: size changes within
        // them do not relaunch it (ConfigChanges).
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            mAtm.setSizeBuckets(r, sizeConfigurations);
        }
    }

    /**
     * The activity's task description (title, icon, colors), kept for its
     * package's task. Its colors (the status bar color, else the primary
     * color) color the Windows title bar (ADR 0166), and it is the task's in
     * {@code AppTask.getTaskInfo}. Its label and icon do not reach the
     * Windows window yet, whose caption and taskbar entry keep the app's
     * (docs/plan/quality-debt.md).
     */
    @Override
    public void setTaskDescription(IBinder token, ActivityManager.TaskDescription values) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || values == null) {
            return;
        }
        mAtm.setTaskDescription(r, values);
        // Not the label: it can be a document's name or a person's.
        Slog.i(TAG, r.component.flattenToShortString() + " task description: "
                + (values.getLabel() != null ? "a label" : "no label") + ", primary color #"
                + Integer.toHexString(values.getPrimaryColor()));
    }

    @Override
    public void setTaskDescriptionOneWay(IBinder token, ActivityManager.TaskDescription values) {
        setTaskDescription(token, values);
    }

    /**
     * The orientation the activity asks for. The window does not turn or
     * change its shape for it: in a window of the other orientation the
     * activity is letterboxed, with the configuration of that letterbox
     * (ADR 0110).
     */
    @Override
    public void setRequestedOrientation(IBinder token, int requestedOrientation) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return;
        }
        Slog.i(TAG, r.component.flattenToShortString() + " requested orientation "
                + requestedOrientation);
        mAtm.setRequestedOrientation(r, requestedOrientation);
    }

    @Override
    public int getRequestedOrientation(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null ? r.requestedOrientation : ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED;
    }

    /**
     * requestDismissKeyguard: Windows' lock screen is not an app's to
     * dismiss, and no app is shown over it. The answer is Android's with
     * no keyguard showing, an error; an app waits for one.
     */
    @Override
    public void dismissKeyguard(IBinder token, IKeyguardDismissCallback callback,
            CharSequence message) {
        if (callback == null) {
            return;
        }
        try {
            callback.onDismissError();
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
    }

    @Override
    public int getDisplayId(IBinder activityToken) {
        return own(activityToken) != null ? Display.DEFAULT_DISPLAY : Display.INVALID_DISPLAY;
    }
}
