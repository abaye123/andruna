package org.andruna.server;

import android.app.ActivityManager;
import android.app.IAppTask;
import android.app.IApplicationThread;
import android.app.TaskInfo;
import android.app.TaskMoveRequestHandler;
import android.app.TaskWindowingLayerRequestHandler;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Point;
import android.graphics.Rect;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.IRemoteCallback;
import android.os.Process;
import android.os.RemoteException;
import android.view.Display;
import android.window.IWindowContainerToken;
import android.window.WindowContainerToken;

import org.andruna.server.ActivityTaskManagerService.ActivityRecord;

import java.util.List;

/**
 * An app's own tasks as {@code ActivityManager.getAppTasks}, {@code
 * getRunningTasks} and {@code getRecentTasks} show them
 * ({@link ActivityTaskManagerService}): what a {@link TaskInfo} says of a
 * task, and {@code ActivityManager.AppTask}, which only the app that asked
 * for it may use.
 */
final class AppTasks {
    /** Window organizers know a task's window by it; there are none. */
    private static final WindowContainerToken NO_ORGANIZER =
            new WindowContainerToken(new IWindowContainerToken.Stub() {});

    private AppTasks() {}

    /** Fills {@code out} for {@code t}; the caller holds the service's lock. */
    static void describe(TaskInfo out, Tasks.Task<ActivityRecord> t, boolean extras,
            boolean visible, boolean focused, ActivityManager.TaskDescription description) {
        ActivityRecord root = t.root();
        ActivityRecord top = t.top();
        Intent intent = ((Intent.FilterComparison) t.base().filter).getIntent();
        out.taskId = t.id;
        out.displayId = Display.DEFAULT_DISPLAY;
        out.isRunning = top != null;
        out.baseIntent = extras ? new Intent(intent) : intent.cloneFilter();
        out.baseIntent.setFlags(intent.getFlags());
        out.realActivity = intent.getComponent();
        out.baseActivity = root != null ? root.component : null;
        out.topActivity = top != null ? top.component : null;
        out.numActivities = t.size();
        out.taskDescription = description != null ? description
                : new ActivityManager.TaskDescription();
        out.supportsMultiWindow = true;
        out.token = NO_ORGANIZER;
        out.positionInParent = new Point();
        out.parentTaskId = Tasks.INVALID_TASK;
        out.launchIntoPipHostTaskId = Tasks.INVALID_TASK;
        out.lastParentTaskIdBeforePip = Tasks.INVALID_TASK;
        out.isVisible = visible;
        out.isVisibleRequested = visible;
        out.isFocused = focused;
        if (root != null) {
            out.effectiveUid = root.uid;
            out.resizeMode = root.info.resizeMode;
            out.isResizeable = ActivityInfo.isResizeableMode(root.info.resizeMode);
        }
        if (top != null) {
            out.topActivityInfo = top.info;
            Configuration c = top.global != null && top.override != null ? top.merged() : null;
            if (c != null) {
                out.configuration.setTo(c);
            }
        }
    }

    /** {@code ActivityManager.AppTask}. */
    static final class AppTask extends IAppTask.Stub {
        private final ActivityTaskManagerService mAtm;
        private final int mId;
        private final int mUid;

        AppTask(ActivityTaskManagerService atm, int id, int uid) {
            mAtm = atm;
            mId = id;
            mUid = uid;
        }

        private void checkCaller() {
            int uid = Binder.getCallingUid();
            if (uid != mUid && uid != Process.SYSTEM_UID) {
                throw new SecurityException("Caller " + mUid
                        + " does not match caller of getAppTasks(): " + uid);
            }
        }

        @Override
        public void finishAndRemoveTask() {
            checkCaller();
            if (!mAtm.removeTaskOf(mUid, mId)) {
                throw new IllegalArgumentException("Unable to find task ID " + mId);
            }
        }

        @Override
        public ActivityManager.RecentTaskInfo getTaskInfo() {
            checkCaller();
            List<ActivityManager.RecentTaskInfo> all = mAtm.recentTasksOf(mUid, mId);
            return all.isEmpty() ? null : all.get(0);
        }

        @Override
        public void moveToFront(IApplicationThread appThread, String callingPackage) {
            checkCaller();
            mAtm.taskToFrontOf(mUid, mId);
        }

        @Override
        public int startActivity(IBinder whoThread, String callingPackage,
                String callingFeatureId, Intent intent, String resolvedType, Bundle options) {
            checkCaller();
            return mAtm.startInTask(mUid, mId, callingPackage, intent, resolvedType);
        }

        /** There is no list of recent tasks to leave the task out of. */
        @Override
        public void setExcludeFromRecents(boolean exclude) {
            checkCaller();
        }

        /**
         * Android lets only a launcher or an app with
         * REPOSITION_SELF_WINDOWS place its window: the user places it.
         */
        @Override
        public void moveTaskTo(int displayId, Rect bounds, IRemoteCallback callback,
                String callingPackage) {
            checkCaller();
            answer(callback, TaskMoveRequestHandler.REMOTE_CALLBACK_RESULT_KEY,
                    TaskMoveRequestHandler.RESULT_FAILED_NO_PERMISSIONS);
        }

        @Override
        public void requestWindowingLayer(int layer, IRemoteCallback callback) {
            checkCaller();
            answer(callback, TaskWindowingLayerRequestHandler.REMOTE_CALLBACK_RESULT_KEY,
                    TaskWindowingLayerRequestHandler.RESULT_FAILED_INSUFFICIENT_PERMISSIONS);
        }

        private static void answer(IRemoteCallback callback, String key, int result) {
            if (callback == null) {
                return;
            }
            Bundle b = new Bundle();
            b.putInt(key, result);
            try {
                callback.sendResult(b);
            } catch (RemoteException e) {
                // The app is gone.
            }
        }
    }
}
