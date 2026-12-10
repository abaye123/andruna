package org.andruna.server;

import android.app.ActivityManager;
import android.app.HandoffActivityData;
import android.app.IActivityClientController;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.RemoteException;
import android.util.Slog;
import android.view.Display;
import android.window.SizeConfigurationBuckets;

import org.andruna.server.gen.UnsupportedIActivityClientController;

/**
 * The activities' reports to the system (ActivityClient in the app): the
 * lifecycle states they reached. A resumed activity is reported to sysd
 * ({@code @andruna resumed <package> <component> <pid>}).
 *
 * <p>Implemented: activityIdle, activityResumed, activityTopResumedStateLost,
 * activityPaused, activityStopped, activityDestroyed, finishActivity,
 * reportSizeConfigurations, getDisplayId, setTaskDescription (kept; its
 * colors color the Windows title bar, ADR 0166), setRequestedOrientation and
 * getRequestedOrientation (recorded; desktop windows keep their shape).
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

    private void state(IBinder token, String state) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            boolean kept = r.life.report(state);
            Slog.i(TAG, r.component.flattenToShortString() + " " + state
                    + (kept ? "" : " (finishing)"));
        }
    }

    @Override
    public void activityIdle(IBinder token, Configuration config, boolean stopProfiling) {
        state(token, "idle");
    }

    @Override
    public void activityResumed(IBinder token, boolean handleSplashScreenExit) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return;
        }
        // One that finished in onCreate or onResume reports it too.
        r.life.report(ActivityLife.RESUMED);
        Control.reply("resumed " + r.component.getPackageName() + " "
                + r.component.flattenToShortString() + " " + r.pid);
        // The title bar follows the resumed activity's colors (ADR 0166).
        mAtm.reportCaption(r);
    }

    @Override
    public void activityTopResumedStateLost(IBinder token) {
        state(token, "top-resumed-lost");
    }

    @Override
    public void activityPaused(IBinder token) {
        state(token, "paused");
    }

    @Override
    public void activityStopped(IBinder token, Bundle state, PersistableBundle persistentState,
            HandoffActivityData handoffActivityData, CharSequence description) {
        state(token, "stopped");
    }

    @Override
    public void activityDestroyed(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r != null) {
            r.life.destroyed();
            Slog.i(TAG, r.component.flattenToShortString() + " destroyed");
        }
        mAtm.remove(token);
    }

    /**
     * The activity finishes: it is destroyed (the app's transaction executor
     * takes it through onPause and onStop first), as ActivityRecord.finishIfPossible
     * does; the activity it was started from gets its result and resumes.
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
            mAtm.destroy(r);
            mAtm.finished(r, resultCode, resultData);
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot finish " + r.component.flattenToShortString(), e);
            return false;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return true;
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
     * color) color the Windows title bar (ADR 0166). Its label and icon do
     * not reach the Windows window yet (its caption and taskbar entry keep
     * the app's label and icon): sysd has no line for them
     * (docs/plan/quality-debt.md); counted.
     */
    @Override
    public void setTaskDescription(IBinder token, ActivityManager.TaskDescription values) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null || values == null) {
            return;
        }
        mAtm.setTaskDescription(r, values);
        Missing.count(r.uid, "activity_task.client.setTaskDescription.window");
        Slog.i(TAG, r.component.flattenToShortString() + " task description: label="
                + values.getLabel() + " primary color #"
                + Integer.toHexString(values.getPrimaryColor()));
    }

    @Override
    public void setTaskDescriptionOneWay(IBinder token, ActivityManager.TaskDescription values) {
        setTaskDescription(token, values);
    }

    /**
     * Records the orientation the activity asks for. The window does not
     * rotate or change its shape for it: a resizable activity in a desktop
     * window keeps the window's orientation, as Android's desktop windowing
     * ignores orientation requests of resizable apps; a non-resizable one
     * keeps the letterbox chosen at launch from its manifest (ADR 0031).
     */
    @Override
    public void setRequestedOrientation(IBinder token, int requestedOrientation) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        if (r == null) {
            return;
        }
        r.requestedOrientation = requestedOrientation;
        Slog.i(TAG, r.component.flattenToShortString() + " requested orientation "
                + requestedOrientation);
    }

    @Override
    public int getRequestedOrientation(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = own(token);
        return r != null ? r.requestedOrientation : ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED;
    }

    @Override
    public int getDisplayId(IBinder activityToken) {
        return own(activityToken) != null ? Display.DEFAULT_DISPLAY : Display.INVALID_DISPLAY;
    }
}
