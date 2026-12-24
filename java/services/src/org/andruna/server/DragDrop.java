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
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.Function;

/**
 * Drags over apps' windows: sysd's notices ({@code DRAG}) become the
 * {@code DragEvent}s of Android's window manager. {@link DragTargets} has
 * the rules.
 *
 * <p>What an app drags itself ({@code View.startDragAndDrop}, ADR 0274)
 * starts here ({@link #perform}) and stays in its task window: sysd's
 * compositor, or the app's, takes the gesture and shows the app's picture at
 * the pointer.
 *
 * <p>Files and text dragged from Windows (ADR 0241) arrive as a global drag
 * of another app, with {@code DRAG_FLAG_GLOBAL_URI_READ}.
 *
 * <p>Before the drop an app sees the ClipDescription only. The dropped
 * files are documents the system holds in sysd; the app reads them once it
 * took the drop's permissions ({@link Permissions}), as on Android.
 */
final class DragDrop {
    private static final String TAG = "AndrunaDragDrop";

    /** The flags of a drag from Windows: another app's, its files for reading. */
    private static final int FLAGS = View.DRAG_FLAG_GLOBAL | View.DRAG_FLAG_GLOBAL_URI_READ;
    /** The flags of a drag that more windows than its source hear of. */
    private static final int ANY_GLOBAL =
            View.DRAG_FLAG_GLOBAL | View.DRAG_FLAG_GLOBAL_SAME_APPLICATION;
    private static final int URI_ACCESS =
            View.DRAG_FLAG_GLOBAL_URI_READ | View.DRAG_FLAG_GLOBAL_URI_WRITE;
    /** DragDropController.DRAG_SHADOW_ALPHA_TRANSPARENT, in thousandths. */
    private static final int SHADOW_PER_MILLE = 707;
    /** How long a window has to answer a drop (DragDropController). */
    private static final long DROP_TIMEOUT_MS = 5000;

    /** The shown windows in a task window, top first, relative to it. */
    interface Windows {
        List<DragTargets.Window<IBinder>> shown(ProcessRun window);
    }

    private final Packages mPackages;
    private final UriGrants mGrants;
    private final Function<IBinder, ActivityTaskManagerService.ActivityRecord> mActivities;
    private final Windows mWindows;
    /**
     * The drags by the task window they are over, whichever run of its
     * process that is of; the lock of their state too.
     */
    private final Map<ProcessRun, Drag> mDrags = new HashMap<>();
    /** The last own drag's number: none an earlier system server used. */
    private long mLastOwn = BrokerCodec.OWN_DRAG + System.currentTimeMillis();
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
        final ProcessRun key;
        final String packageName;
        final int uid;
        final int flags;
        /** The window the app drags from; null: a drag from Windows. */
        final IBinder source;
        /** What {@code performDrag} gives the app for an own drag. */
        final IBinder token = new Binder();
        final DragTargets<IBinder> targets;
        /** The pixel of an own drag's picture that is at the pointer. */
        float offsetX;
        float offsetY;
        ClipDescription description;
        ClipData data;
        /**
         * Another drag that came over the app while this one's drop is not
         * answered: its entering, where it is now.
         */
        BrokerCodec.Message next;

        /** A drag from Windows. */
        Drag(long id, ProcessRun key, int uid) {
            this(id, key, uid, FLAGS, null, 0);
        }

        /** With a {@code source}, one of the app's own. */
        Drag(long id, ProcessRun key, int uid, int flags, IBinder source, int targetSdk) {
            this.id = id;
            this.key = key;
            this.packageName = key.key.packageName;
            this.uid = uid;
            this.flags = flags;
            this.source = source;
            // DragState.isValidDropTarget.
            boolean all = source == null
                    || ((flags & ANY_GLOBAL) != 0 && targetSdk >= Build.VERSION_CODES.N);
            this.targets = new DragTargets<>(this, w -> all || w.equals(source));
        }

        private void send(IBinder w, int action, float x, float y, int flags,
                ClipDescription d, ClipData clip, IDragAndDropPermissions p, boolean result) {
            DragEvent e = DragEvent.obtain(action, x, y, offsetX, offsetY,
                    Display.DEFAULT_DISPLAY, flags, null, d, clip, null, p, result);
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
            send(w, DragEvent.ACTION_DRAG_STARTED, x, y, flags, description, null, null, false);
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
            // What the app dragged itself it can read anyway.
            Permissions p = source == null ? new Permissions(packageName, uid, data)
                    : (flags & View.DRAG_FLAG_GLOBAL) != 0 && (flags & URI_ACCESS) != 0
                            && data != null ? new Permissions(packageName, uid, null) : null;
            send(w, DragEvent.ACTION_DROP, x, y, 0, description, data, p, false);
        }

        @Override
        public void ended(IBinder w, float x, float y, boolean result) {
            // Only the app that drags hears where nobody took it.
            boolean where = source != null && !result;
            send(w, DragEvent.ACTION_DRAG_ENDED, where ? x : 0, where ? y : 0, flags, null, null,
                    null, result);
        }

        @Override
        public void accepting(boolean on) {
            if (source != null) {
                return; // Nothing at the pointer says so.
            }
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.DRAG_ACCEPT,
                    new BrokerCodec.Caller(uid, packageName));
            m.drag = id;
            m.flag = on;
            tell(m);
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
        ProcessRun key = new ProcessRun(new ProcessKey(m.name, m.process), 0, m.window);
        synchronized (mDrags) {
            Drag d = mDrags.get(key);
            if (m.drag >= BrokerCodec.OWN_DRAG) {
                if (d != null && d.id == m.drag) {
                    own(d, m);
                }
                return;
            }
            if (d != null && d.source != null) {
                // One drag at a time: the app's own goes on.
                if (m.action == BrokerCodec.DRAG_ENTER) {
                    new Drag(m.drag, key, d.uid).accepting(false);
                }
                return;
            }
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
                    drop(d, m.x, m.y);
                }
                default -> {
                    d.targets.end(false);
                    mDrags.remove(key);
                }
            }
        }
    }

    /** What the pointer of the app's own drag {@code d} did. */
    private void own(Drag d, BrokerCodec.Message m) {
        switch (m.action) {
            case BrokerCodec.DRAG_MOVE ->
                    d.targets.at(mWindows.shown(d.key), m.x, m.y);
            case BrokerCodec.DRAG_LEAVE -> d.targets.leave();
            case BrokerCodec.DRAG_DROP -> drop(d, m.x, m.y);
            case BrokerCodec.DRAG_END -> {
                d.targets.end(false);
                done(d);
            }
            default -> Slog.w(TAG, "unexpected step " + m.action + " of an own drag");
        }
    }

    private void drop(Drag d, int x, int y) {
        if (d.targets.drop(mWindows.shown(d.key), x, y)) {
            mWork.schedule(() -> timeout(d), DROP_TIMEOUT_MS, TimeUnit.MILLISECONDS);
        } else {
            done(d);
        }
    }

    /**
     * IWindowSession.performDrag: {@code window} in {@code task} drags {@code data}, with
     * the pointer {@code pointer} of the device {@code device} that is down
     * in it. {@code shadow} is the app's surface with the picture shown at
     * the pointer. Returns the drag's token, or null when there is no drag.
     */
    IBinder perform(ProcessRun task, int uid, IBinder window, int flags, int device,
            int pointer, int shadow, float thumbX, float thumbY, ClipData data) {
        ProcessRun process = task.anyRun();
        String packageName = process.key.packageName;
        Drag d;
        synchronized (mDrags) {
            if (mDrags.containsKey(process)) {
                Slog.w(TAG, "Drag already in progress in " + packageName);
                return null;
            }
            if (!touchable(process, window)) {
                Slog.w(TAG, "a window of " + packageName + " that takes no touches cannot drag");
                return null;
            }
            ApplicationInfo ai = mPackages.applicationInfo(packageName, 0);
            d = new Drag(++mLastOwn, process, uid, flags, window,
                    ai != null ? ai.targetSdkVersion : 0);
            d.offsetX = thumbX;
            d.offsetY = thumbY;
            d.data = data;
            d.description = data != null ? data.getDescription() : null;
            // From here on: the first steps may come before sysd's answer.
            mDrags.put(process, d);
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.DRAG_START,
                new BrokerCodec.Caller(uid, packageName));
        m.process = process.key.processName;
        m.window = process.window;
        m.drag = d.id;
        m.device = device;
        m.pointer = pointer;
        m.shadow = Math.max(shadow, 0);
        m.x = Math.round(thumbX);
        m.y = Math.round(thumbY);
        m.perMille = (flags & View.DRAG_FLAG_OPAQUE) != 0 ? 1000 : SHADOW_PER_MILLE;
        BrokerCodec.Message started = null;
        try {
            // After what is still to be said of an earlier drag.
            started = mWork.submit(() -> {
                Broker b = Broker.get(0);
                return b != null ? b.call(m, Broker.CALL_TIMEOUT_MS) : null;
            }).get();
        } catch (ExecutionException e) {
            Slog.w(TAG, "sysd did not start a drag: " + e.getCause().getMessage());
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        synchronized (mDrags) {
            if (started == null || started.kind != BrokerCodec.DRAG_STARTED || !started.flag) {
                Slog.w(TAG, "no drag in " + packageName + ": its pointer is not down");
                d.targets.end(false);
                done(d);
                return null;
            }
            d.targets.begin(mWindows.shown(process), started.x, started.y);
        }
        return d.token;
    }

    private boolean touchable(ProcessRun process, IBinder window) {
        for (DragTargets.Window<IBinder> w : mWindows.shown(process)) {
            if (w.id.equals(window)) {
                return !w.untouchable;
            }
        }
        return false;
    }

    /** IWindowSession.cancelDragAndDrop: {@code uid} ends its drag {@code token}. */
    void cancel(int uid, IBinder token) {
        synchronized (mDrags) {
            Drag d = mDrags.values().stream().filter(o -> o.uid == uid && o.token == token)
                    .findFirst().orElse(null);
            if (d == null || d.targets.awaitsResult()) {
                throw new IllegalStateException(
                        "cancelDragAndDrop() does not match prepareDrag()");
            }
            d.targets.end(false);
            done(d);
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

    /** {@code d} has ended. */
    private void done(Drag d) {
        if (!mDrags.remove(d.key, d)) {
            return;
        }
        if (d.source != null) {
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.DRAG_FINISH,
                    new BrokerCodec.Caller(d.uid, d.packageName));
            m.drag = d.id;
            tell(m);
        } else if (d.next != null) {
            notice(d.next);
        }
    }

    /** Tells sysd, after what it was told before. */
    private void tell(BrokerCodec.Message m) {
        mWork.execute(() -> {
            Broker b = Broker.get(0);
            try {
                if (b != null) {
                    b.call(m, Broker.CALL_TIMEOUT_MS);
                }
            } catch (java.io.IOException | RuntimeException e) {
                Slog.w(TAG, "sysd did not hear of a drag: " + e.getMessage());
            }
        });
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
    void recipient(ProcessRun task, IBinder window, boolean entered) {
        synchronized (mDrags) {
            Drag d = mDrags.get(task.anyRun());
            if (d != null) {
                d.targets.recipient(window, entered);
            }
        }
    }

    /** IWindowSession.reportDropResult. */
    void dropResult(ProcessRun task, IBinder window, boolean consumed) {
        synchronized (mDrags) {
            Drag d = mDrags.get(task.anyRun());
            if (d == null) {
                // Too late: the drag ended without it.
                Slog.w(TAG, "a drop result of " + task + " with no drag");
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
     * until the app takes it, for an activity or until it lets go. Without
     * a clip there is nothing to give.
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
            for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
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
