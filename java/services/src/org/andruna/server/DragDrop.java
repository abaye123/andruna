package org.andruna.server;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.net.Uri;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.RemoteException;
import android.util.Slog;
import android.view.Display;
import android.view.DragEvent;
import android.view.IWindow;
import android.view.View;

import com.android.internal.view.IDragAndDropPermissions;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.Function;

/**
 * Files and text dragged from Windows onto apps' windows (ADR 0241): sysd's
 * notices ({@code DRAG}) become the {@code DragEvent}s Android's window
 * manager sends for a global drag of another app, with
 * {@code DRAG_FLAG_GLOBAL_URI_READ}. {@link DragTargets} has the rules.
 *
 * <p>Before the drop an app sees the ClipDescription only. The dropped
 * files are documents the system holds in sysd; the app reads them once it
 * took the drop's permissions ({@link Permissions}), as on Android.
 */
final class DragDrop {
    private static final String TAG = "AndrunaDragDrop";

    /** The flags of a drag from Windows: another app's, its files for reading. */
    private static final int FLAGS = View.DRAG_FLAG_GLOBAL | View.DRAG_FLAG_GLOBAL_URI_READ;
    /** How long a window has to answer a drop (DragDropController). */
    private static final long DROP_TIMEOUT_MS = 5000;

    /** The shown windows of a process, top first, relative to its task window. */
    interface Windows {
        List<DragTargets.Window<IBinder>> shown(ProcessKey process);
    }

    private final Packages mPackages;
    private final UriGrants mGrants;
    private final Function<IBinder, ActivityTaskManagerService.ActivityRecord> mActivities;
    private final Windows mWindows;
    /** The drags by the process whose window they are over; the lock of their state too. */
    private final Map<ProcessKey, Drag> mDrags = new HashMap<>();
    /** Calls to sysd, in order, and the timeouts. */
    private final ScheduledThreadPoolExecutor mWork;

    DragDrop(Packages packages, UriGrants grants,
            Function<IBinder, ActivityTaskManagerService.ActivityRecord> activities,
            Windows windows) {
        mPackages = packages;
        mGrants = grants;
        mActivities = activities;
        mWindows = windows;
        mWork = new ScheduledThreadPoolExecutor(1, r -> {
            Thread t = new Thread(r, "andruna-drag");
            t.setDaemon(true);
            return t;
        });
    }

    /** One drag over one window. */
    private final class Drag implements DragTargets.Out<IBinder> {
        final long id;
        final ProcessKey key;
        final String packageName;
        final int uid;
        final DragTargets<IBinder> targets = new DragTargets<>(this);
        ClipDescription description;
        ClipData data;
        /**
         * Another drag that came over the app while this one's drop is not
         * answered: its entering, where it is now.
         */
        BrokerCodec.Message next;

        Drag(long id, ProcessKey key, int uid) {
            this.id = id;
            this.key = key;
            this.packageName = key.packageName;
            this.uid = uid;
        }

        private void send(IBinder w, int action, float x, float y, int flags,
                ClipDescription d, ClipData clip, IDragAndDropPermissions p, boolean result) {
            DragEvent e = DragEvent.obtain(action, x, y, 0, 0, Display.DEFAULT_DISPLAY, flags,
                    null, d, clip, null, p, result);
            try {
                IWindow.Stub.asInterface(w).dispatchDragEvent(e);
            } catch (RemoteException | RuntimeException ex) {
                Slog.w(TAG, "drag event " + action + " not delivered to " + packageName, ex);
            } finally {
                e.recycle();
            }
        }

        @Override
        public void started(IBinder w, float x, float y) {
            send(w, DragEvent.ACTION_DRAG_STARTED, x, y, FLAGS, description, null, null, false);
        }

        @Override
        public void location(IBinder w, float x, float y) {
            send(w, DragEvent.ACTION_DRAG_LOCATION, x, y, 0, null, null, null, false);
        }

        @Override
        public void exited(IBinder w) {
            send(w, DragEvent.ACTION_DRAG_EXITED, 0, 0, 0, null, null, null, false);
        }

        @Override
        public void dropped(IBinder w, float x, float y) {
            send(w, DragEvent.ACTION_DROP, x, y, 0, description, data,
                    new Permissions(packageName, uid, data), false);
        }

        @Override
        public void ended(IBinder w, boolean result) {
            send(w, DragEvent.ACTION_DRAG_ENDED, 0, 0, FLAGS, null, null, null, result);
        }

        @Override
        public void accepting(boolean on) {
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.DRAG_ACCEPT,
                    new BrokerCodec.Caller(uid, packageName));
            m.drag = id;
            m.flag = on;
            mWork.execute(() -> {
                Broker b = Broker.get(0);
                try {
                    if (b != null) {
                        b.call(m, Broker.CALL_TIMEOUT_MS);
                    }
                } catch (java.io.IOException | RuntimeException e) {
                    Slog.w(TAG, "sysd did not hear of a drop target: " + e.getMessage());
                }
            });
        }
    }

    /** Listens to sysd's notices from when its channel connects. */
    void start() {
        Thread t = new Thread(() -> {
            Broker b = Broker.get(Long.MAX_VALUE / 2);
            if (b != null) {
                b.addNoticeListener(this::notice);
            }
        }, "andruna-drag-connect");
        t.setDaemon(true);
        t.start();
    }

    /** A notice of sysd's; does not wait for anything. */
    void notice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.DRAG) {
            return;
        }
        ProcessKey key = new ProcessKey(m.name, m.process);
        synchronized (mDrags) {
            Drag d = mDrags.get(key);
            if (d != null && d.id != m.drag && d.targets.awaitsResult()) {
                // One drag at a time, as DragDropController: the app's
                // answer names none, and would count for the wrong one. The
                // new one starts with the answer, if it is still there.
                hold(d, m);
                return;
            }
            if (d != null && (d.id != m.drag || d.targets.ended())) {
                d.targets.end(false);
                mDrags.remove(key);
                d = null;
            }
            if (d == null) {
                // Only an entered window starts a drag.
                if (m.action != BrokerCodec.DRAG_ENTER) {
                    return;
                }
                ApplicationInfo ai = mPackages.applicationInfo(m.name, 0);
                if (ai == null) {
                    return;
                }
                d = new Drag(m.drag, key, mPackages.uid(m.name));
                if (ai.targetSdkVersion < Build.VERSION_CODES.N) {
                    // Drags between apps came with Android 7: an app for an
                    // older one hears of none (targetWindowSupportsGlobalDrag).
                    d.accepting(false);
                    return;
                }
                d.description = ClipboardService.description(m.clip);
                mDrags.put(key, d);
            }
            switch (m.action) {
                case BrokerCodec.DRAG_ENTER, BrokerCodec.DRAG_MOVE ->
                        d.targets.at(mWindows.shown(key), m.x, m.y);
                case BrokerCodec.DRAG_LEAVE -> d.targets.leave();
                case BrokerCodec.DRAG_DROP -> {
                    d.data = ClipboardService.fromBroker(m.clip, true);
                    d.description = d.data.getDescription();
                    if (d.targets.drop(mWindows.shown(key), m.x, m.y)) {
                        Drag dropped = d;
                        mWork.schedule(() -> timeout(dropped), DROP_TIMEOUT_MS,
                                TimeUnit.MILLISECONDS);
                    } else {
                        mDrags.remove(key);
                    }
                }
                default -> {
                    d.targets.end(false);
                    mDrags.remove(key);
                }
            }
        }
    }

    private void hold(Drag d, BrokerCodec.Message m) {
        switch (m.action) {
            case BrokerCodec.DRAG_ENTER -> {
                d.next = m;
                new Drag(m.drag, d.key, d.uid).accepting(false);
            }
            case BrokerCodec.DRAG_MOVE -> {
                if (d.next != null) {
                    d.next.x = m.x;
                    d.next.y = m.y;
                }
            }
            case BrokerCodec.DRAG_DROP -> {
                Slog.w(TAG, m.name + " did not answer a drop yet: another is lost");
                d.next = null;
            }
            default -> d.next = null;
        }
    }

    /** The drop of {@code d} is answered, or was not in time. */
    private void done(Drag d) {
        if (mDrags.remove(d.key, d) && d.next != null) {
            notice(d.next);
        }
    }

    private void timeout(Drag d) {
        synchronized (mDrags) {
            if (!d.targets.ended()) {
                Slog.w(TAG, d.packageName + " did not answer a drop");
                d.targets.end(false);
            }
            done(d);
        }
    }

    /** IWindowSession.dragRecipientEntered and dragRecipientExited. */
    void recipient(ProcessKey key, IBinder window, boolean entered) {
        synchronized (mDrags) {
            Drag d = mDrags.get(key);
            if (d != null) {
                d.targets.recipient(window, entered);
            }
        }
    }

    /** IWindowSession.reportDropResult. */
    void dropResult(ProcessKey key, IBinder window, boolean consumed) {
        synchronized (mDrags) {
            Drag d = mDrags.get(key);
            if (d == null) {
                // Too late: the drag ended without it.
                Slog.w(TAG, "a drop result of " + key + " with no drag");
                return;
            }
            if (!d.targets.result(window, consumed)) {
                throw new IllegalStateException("reportDropResult() by non-recipient");
            }
            done(d);
        }
    }

    /**
     * The access to one drop's files (DragAndDropPermissionsHandler): none
     * until the app takes it, for an activity or until it lets go.
     */
    private final class Permissions extends IDragAndDropPermissions.Stub {
        private final String mPackage;
        private final int mUid;
        private final List<Uri> mUris = new ArrayList<>();
        /** The activity or the object the grants are bound to, or null. */
        private Object mOwner;
        private boolean mTransient;

        Permissions(String packageName, int uid, ClipData clip) {
            mPackage = packageName;
            mUid = uid;
            for (int i = 0; i < clip.getItemCount(); i++) {
                Uri uri = clip.getItemAt(i).getUri();
                if (uri != null) {
                    mUris.add(uri);
                }
            }
        }

        private void checkCaller() {
            if (Binder.getCallingUid() != mUid) {
                throw new SecurityException("the drop was not on uid " + Binder.getCallingUid());
            }
        }

        @Override
        public synchronized void take(IBinder activityToken) {
            checkCaller();
            if (mOwner != null) {
                return;
            }
            ActivityTaskManagerService.ActivityRecord r = activityToken != null
                    ? mActivities.apply(activityToken) : null;
            if (r == null || r.uid != mUid) {
                throw new IllegalArgumentException("no such activity");
            }
            mOwner = r.token;
            mGrants.giveDropped(mPackage, mUid, mUris, mOwner, Binder.getCallingPid());
            if (mActivities.apply(activityToken) == null) {
                // It ended in between, and with it what it held before.
                mGrants.end(mOwner);
            }
        }

        @Override
        public synchronized void takeTransient() {
            checkCaller();
            if (mOwner != null) {
                return;
            }
            mOwner = new Object();
            mTransient = true;
            mGrants.giveDropped(mPackage, mUid, mUris, mOwner, Binder.getCallingPid());
        }

        @Override
        public synchronized void release() {
            checkCaller();
            letGo();
        }

        private void letGo() {
            if (mOwner == null) {
                return;
            }
            mGrants.endDropped(mUris, mOwner);
            mOwner = null;
            mTransient = false;
        }

        /**
         * The app no longer has the object: what it took without an
         * activity ends, as on Android.
         */
        @Override
        @SuppressWarnings("removal")
        protected void finalize() throws Throwable {
            try {
                synchronized (this) {
                    if (mTransient) {
                        letGo();
                    }
                }
            } finally {
                super.finalize();
            }
        }
    }
}
