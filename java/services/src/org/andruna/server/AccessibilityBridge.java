package org.andruna.server;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.content.ComponentName;
import android.content.pm.ApplicationInfo;
import android.content.pm.ResolveInfo;
import android.content.pm.ServiceInfo;
import android.graphics.Rect;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.LongArray;
import android.util.Slog;
import android.util.SparseArray;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.IAccessibilityInteractionConnection;
import android.view.accessibility.IAccessibilityInteractionConnectionCallback;
import android.view.accessibility.IAccessibilityManagerClient;

import com.android.internal.util.IntPair;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/**
 * Windows' assistive technology as Android's one accessibility service
 * (ADR 0269). The process that owns an app's window answers Windows' UI
 * Automation; what it needs of the app's views it asks here
 * ({@link AccessibilityWire}), and this asks the app's windows through the
 * connections their ViewRootImpls registered, as Android's accessibility
 * manager does for a service.
 *
 * <p>Accessibility is on for a process while a screen reader runs in
 * Windows, or while a UI Automation client listens to its window; touch
 * exploration only while a screen reader runs. Otherwise the process has no
 * connection and sends no events.
 *
 * <p>A process can have several task windows (ADR 0270). Each is asked for by
 * itself, and hears only of what is in it; that accessibility is on is one
 * state for the process, as its AccessibilityManager is.
 *
 * <p>Everything is kept per process run ({@link ProcessRun}). Calls into
 * apps are one way: an app that does not answer keeps nothing waiting but
 * its own few requests, which end after {@link #ANSWER_MS}.
 */
final class AccessibilityBridge {
    private static final String TAG = "AndrunaAccessibility";

    /** How long an app may take to answer; the asker stopped waiting before. */
    private static final long ANSWER_MS = 5_000;
    /**
     * After this long without an answer the node is asked for alone: with
     * long texts, a node and those below it can be more than one Binder
     * transaction takes, and the app's answer is then lost.
     */
    private static final long ALONE_MS = 600;
    /** The most requests of one process its windows have not answered. */
    private static final int MAX_PENDING = 32;
    /** The most windows, and AccessibilityManagers, of one process. */
    private static final int MAX_WINDOWS = 64;
    private static final int MAX_CLIENTS = 16;
    /** The most events of one task window on their way to it. */
    private static final int MAX_TOLD = 64;
    /** The most requests of one process that wait for it to register. */
    private static final int MAX_WAITING = 32;
    /** The most processes somebody listens to that did not attach yet. */
    private static final int MAX_EARLY = 64;
    /**
     * How long a question waits for the app's windows to register: less than
     * the 2 s its client waits, so the answer still finds it.
     */
    private static final long CONNECT_MS = 1_000;
    private static final long CONNECT_POLL_MS = 25;
    /** Changes of one node are told together, this long after the first. */
    private static final long EVENTS_MS = 80;
    /** More changed nodes than this at once are told as one of the window. */
    private static final int MAX_CHANGED = 24;

    private static final int FETCH = AccessibilityNodeInfo.FLAG_PREFETCH_DESCENDANTS_HYBRID
            | AccessibilityNodeInfo.FLAG_PREFETCH_UNINTERRUPTIBLE
            | AccessibilityNodeInfo.FLAG_SERVICE_REQUESTS_REPORT_VIEW_IDS;

    private static final java.lang.reflect.Field LABELED_BY = labeledByField("mLabeledById");
    private static final java.lang.reflect.Field LABELED_BY_LIST = labeledByField("mLabeledByIds");

    /** A window whose ViewRootImpl registered. */
    private static final class Connection {
        final int id;
        final ProcessRun run;
        final int uid;
        final IBinder window;
        final IAccessibilityInteractionConnection connection;
        /** The task window it is in; null until the window service knows. */
        private ProcessRun task;
        /** Its nodes are asked for one by one. */
        boolean alone;

        Connection(int id, ProcessRun run, int uid, IBinder window,
                IAccessibilityInteractionConnection connection) {
            this.id = id;
            this.run = run;
            this.uid = uid;
            this.window = window;
            this.connection = connection;
        }

        /** The task window it is in; the process's first one while that is not known. */
        ProcessRun task() {
            if (task == null) {
                task = WindowSession.taskWindowOf(window);
            }
            return task != null && task.process().equals(run) ? task : run;
        }
    }

    /** One task window of a process, for a UI Automation client that listens to it. */
    private static final class Screen {
        final ProcessRun run;
        /** Changes not told yet: the key's kind, window and node. */
        final Map<Change, Boolean> changes = new LinkedHashMap<>();
        boolean flushing;
        /** Events posted and not sent. */
        int told;

        Screen(ProcessRun run) {
            this.run = run;
        }
    }

    /** One process with an AccessibilityManager. */
    private static final class App {
        final ProcessRun run;
        /** -1 until its AccessibilityManager comes. */
        int uid = -1;
        final Map<IBinder, IAccessibilityManagerClient> clients = new HashMap<>();
        /** The task windows a UI Automation client listens to, by number. */
        final Map<Integer, Screen> listening = new TreeMap<>();
        /** The state flags its clients were told. */
        int state;
        int pending;

        App(ProcessRun run) {
            this.run = run;
        }
    }

    private static final class Change {
        final int kind;
        final int window;
        final long node;

        Change(int kind, int window, long node) {
            this.kind = kind;
            this.window = window;
            this.node = node;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Change c && c.kind == kind && c.window == window && c.node == node;
        }

        @Override
        public int hashCode() {
            return java.util.Objects.hash(kind, window, node);
        }
    }

    /** A question to a window. */
    private static final class Pending {
        final App app;
        /** The task window whose client asks. */
        final ProcessRun task;
        final AccessibilityWire.Request request;
        final int window;
        /** Asked again without the nodes below. */
        boolean again;

        Pending(App app, ProcessRun task, AccessibilityWire.Request request, int window) {
            this.app = app;
            this.task = task;
            this.request = request;
            this.window = window;
        }
    }

    private final Control mControl;
    private final Object mLock = new Object();
    private final Map<Integer, App> mApps = new HashMap<>();
    private final EarlyListeners mEarly = new EarlyListeners(MAX_EARLY);
    private final SparseArray<Connection> mConnections = new SparseArray<>();
    private final SparseArray<Pending> mPending = new SparseArray<>();
    private int mNextWindow = 1;
    private int mNextInteraction = 1;
    private boolean mScreenReader;
    private Handler mHandler;
    /** By process id; only the handler's thread uses it. */
    private final Map<Integer, Integer> mWaiting = new HashMap<>();

    AccessibilityBridge(Control control) {
        mControl = control;
    }

    void start() {
        mControl.setExitListener(pid -> {
            synchronized (mLock) {
                mEarly.ended(pid);
            }
        });
        mControl.addWindowClosedListener(this::windowClosed);
        Broker.addStandingListener(this::notice);
    }

    /** The task window {@code run} is gone, and with it whoever listened to it. */
    private void windowClosed(ProcessRun run) {
        synchronized (mLock) {
            mEarly.closed(run.pid, run.window);
            App a = mApps.get(run.pid);
            if (a != null && a.run.equals(run.process())
                    && a.listening.remove(run.window) != null) {
                updateLocked(a);
            }
        }
    }

    /** Started when the first request or event comes, not before. */
    private Handler handler() {
        synchronized (mLock) {
            if (mHandler == null) {
                HandlerThread t = new HandlerThread("andruna-accessibility");
                t.start();
                mHandler = new Handler(t.getLooper());
            }
            return mHandler;
        }
    }

    private void notice(BrokerCodec.Message m) {
        if (m.kind == BrokerCodec.SCREEN_READER) {
            synchronized (mLock) {
                mScreenReader = m.flag;
                for (App a : mApps.values()) {
                    updateLocked(a);
                }
            }
        } else if (m.kind == BrokerCodec.ACCESSIBILITY) {
            AccessibilityWire.Request q;
            try {
                q = AccessibilityWire.decode(m.data);
            } catch (AccessibilityWire.DecodeException e) {
                Slog.w(TAG, "bad request of " + m.name + ": " + e.getMessage());
                return;
            }
            String pkg = m.name;
            int pid = (int) m.request;
            int window = m.window;
            long until = SystemClock.uptimeMillis() + CONNECT_MS;
            handler().post(() -> request(pkg, pid, window, q, until));
        }
    }

    // The state.

    private int stateLocked(App a) {
        int s = 0;
        if (mScreenReader || !a.listening.isEmpty()) {
            s |= AccessibilityManager.STATE_FLAG_ACCESSIBILITY_ENABLED;
        }
        if (mScreenReader) {
            s |= AccessibilityManager.STATE_FLAG_TOUCH_EXPLORATION_ENABLED;
        }
        return s;
    }

    private static int eventTypes(int state) {
        return state != 0 ? AccessibilityEvent.TYPES_ALL_MASK : 0;
    }

    private void updateLocked(App a) {
        int state = stateLocked(a);
        if (state == a.state) {
            return;
        }
        a.state = state;
        for (IAccessibilityManagerClient c : a.clients.values()) {
            try {
                c.setRelevantEventTypes(eventTypes(state));
                c.setState(state);
                c.notifyServicesStateChanged(0);
            } catch (RemoteException e) {
                // It died; its death removes it.
            }
        }
    }

    /** {@code AccessibilityManager}'s state flags and event types for the caller. */
    long addClient(IAccessibilityManagerClient client, int pid, int uid) {
        ProcessRun run = mControl.runs().of(pid);
        if (run == null || client == null) {
            return 0;
        }
        IBinder b = client.asBinder();
        synchronized (mLock) {
            App a = appLocked(run);
            a.uid = uid;
            if (a.clients.size() >= MAX_CLIENTS && !a.clients.containsKey(b)) {
                return 0;
            }
            try {
                if (a.clients.put(b, client) == null) {
                    b.linkToDeath(() -> clientDied(run, b), 0);
                }
            } catch (RemoteException e) {
                clientDied(run, b);
                return 0;
            }
            return IntPair.of(a.state, eventTypes(a.state));
        }
    }

    /** The entry of {@code run}, a process that lives. */
    private App appLocked(ProcessRun run) {
        App a = mApps.get(run.pid);
        if (a == null || !a.run.equals(run)) {
            // Those that ended before their AccessibilityManager came.
            mApps.values().removeIf(x -> !x.run.equals(mControl.runs().of(x.run.pid)));
            a = new App(run);
            for (int window : mEarly.take(run)) {
                a.listening.put(window, new Screen(run.inWindow(window)));
            }
            a.state = stateLocked(a);
            mApps.put(run.pid, a);
        }
        return a;
    }

    boolean removeClient(IAccessibilityManagerClient client, int pid) {
        ProcessRun run = mControl.runs().of(pid);
        if (run == null || client == null) {
            return false;
        }
        synchronized (mLock) {
            App a = mApps.get(pid);
            return a != null && a.run.equals(run) && a.clients.remove(client.asBinder()) != null;
        }
    }

    private void clientDied(ProcessRun run, IBinder client) {
        synchronized (mLock) {
            App a = mApps.get(run.pid);
            if (a == null || !a.run.equals(run)) {
                return;
            }
            a.clients.remove(client);
            if (a.clients.isEmpty()) {
                // A process has one client for its life: it ended.
                mApps.remove(run.pid);
                for (int i = mConnections.size() - 1; i >= 0; i--) {
                    if (mConnections.valueAt(i).run.equals(run)) {
                        mConnections.removeAt(i);
                    }
                }
                for (int i = mPending.size() - 1; i >= 0; i--) {
                    if (mPending.valueAt(i).app == a) {
                        mPending.removeAt(i);
                    }
                }
            }
        }
    }

    /**
     * What stands for Windows' assistive technology while accessibility is
     * on for the calling process: toolkits ask for a service that is on
     * before they build their tree. It says no more than that one is there.
     */
    List<AccessibilityServiceInfo> services(int feedbackType, int pid) {
        synchronized (mLock) {
            App a = mApps.get(pid);
            boolean on = a != null ? stateLocked(a) != 0
                    : mScreenReader && mControl.runs().of(pid) != null;
            if (!on) {
                return List.of();
            }
        }
        AccessibilityServiceInfo info = service();
        return (info.feedbackType & feedbackType) != 0 ? List.of(info) : List.of();
    }

    private static AccessibilityServiceInfo service() {
        ServiceInfo s = new ServiceInfo();
        s.packageName = "android";
        s.name = "org.andruna.server.WindowsAssistiveTechnology";
        s.nonLocalizedLabel = "Windows";
        s.enabled = true;
        s.exported = true;
        s.permission = android.Manifest.permission.BIND_ACCESSIBILITY_SERVICE;
        s.applicationInfo = new ApplicationInfo();
        s.applicationInfo.packageName = s.packageName;
        s.applicationInfo.uid = Process.SYSTEM_UID;
        s.applicationInfo.flags = ApplicationInfo.FLAG_SYSTEM;
        s.applicationInfo.targetSdkVersion = android.os.Build.VERSION.SDK_INT;
        ResolveInfo r = new ResolveInfo();
        r.serviceInfo = s;
        r.nonLocalizedLabel = s.nonLocalizedLabel;
        AccessibilityServiceInfo info = new AccessibilityServiceInfo();
        info.setComponentName(new ComponentName(s.packageName, s.name));
        info.setResolveInfo(r);
        info.eventTypes = AccessibilityEvent.TYPES_ALL_MASK;
        info.feedbackType = AccessibilityServiceInfo.FEEDBACK_SPOKEN;
        info.flags = AccessibilityServiceInfo.DEFAULT
                | AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS;
        info.setCapabilities(AccessibilityServiceInfo.CAPABILITY_CAN_RETRIEVE_WINDOW_CONTENT);
        return info;
    }

    // The windows.

    /** The window's accessibility id; -1 when it is not an app's. */
    int addConnection(IBinder window, IAccessibilityInteractionConnection connection, int pid,
            int uid) {
        ProcessRun run = mControl.runs().of(pid);
        if (run == null || window == null || connection == null) {
            return -1;
        }
        Connection c;
        synchronized (mLock) {
            int same = -1;
            int windows = 0;
            for (int i = 0; i < mConnections.size(); i++) {
                Connection old = mConnections.valueAt(i);
                if (old.window.equals(window)) {
                    if (!old.run.equals(run)) {
                        return -1;
                    }
                    same = i;
                } else if (old.run.equals(run)) {
                    windows++;
                }
            }
            if (windows >= MAX_WINDOWS) {
                Slog.w(TAG, run + " has too many windows; one more is not read");
                return -1;
            }
            if (same >= 0) {
                mConnections.removeAt(same);
            }
            c = new Connection(mNextWindow++, run, uid, window, connection);
            mConnections.put(c.id, c);
        }
        try {
            connection.asBinder().linkToDeath(() -> {
                synchronized (mLock) {
                    mConnections.remove(c.id);
                }
            }, 0);
        } catch (RemoteException e) {
            synchronized (mLock) {
                mConnections.remove(c.id);
            }
            return -1;
        }
        synchronized (mLock) {
            windowsChangedLocked(c.task());
        }
        return c.id;
    }

    void removeConnection(IBinder window, int pid) {
        ProcessRun run = mControl.runs().of(pid);
        if (run == null || window == null) {
            return;
        }
        synchronized (mLock) {
            for (int i = mConnections.size() - 1; i >= 0; i--) {
                Connection c = mConnections.valueAt(i);
                if (c.run.equals(run) && c.window.equals(window)) {
                    mConnections.removeAt(i);
                    windowsChangedLocked(c.task());
                }
            }
        }
    }

    private void windowsChangedLocked(ProcessRun task) {
        App a = mApps.get(task.pid);
        Screen s = a != null && a.run.equals(task.process()) ? a.listening.get(task.window) : null;
        if (s != null) {
            changeLocked(s, new Change(AccessibilityWire.WINDOWS_CHANGED, -1, 0));
        }
    }

    // Requests.

    /** The request {@code q} of the task window {@code number} of a process. */
    private void request(String pkg, int pid, int number, AccessibilityWire.Request q,
            long until) {
        if (q.op == AccessibilityWire.LISTEN) {
            listen(pkg, pid, number, q.on);
            return;
        }
        ProcessRun run = mControl.runs().of(pid);
        if (run == null) {
            // The process did not attach yet, or ended.
            again(pkg, pid, number, q, until);
            return;
        }
        if (!run.key.packageName.equals(pkg)) {
            Slog.w(TAG, "a request of " + pkg + " names the process " + run);
            return;
        }
        App a;
        synchronized (mLock) {
            a = appLocked(run);
        }
        ProcessRun task = run.inWindow(number);
        switch (q.op) {
            case AccessibilityWire.WINDOWS -> {
                List<AccessibilityWire.Window> windows = windows(task, !late(until));
                if (windows == null) {
                    again(pkg, pid, number, q, until);
                } else {
                    send(a, task, AccessibilityWire.windows(q.seq, windows));
                }
            }
            case AccessibilityWire.FOCUS -> {
                List<AccessibilityWire.Window> windows = windows(task, !late(until));
                if (windows == null) {
                    again(pkg, pid, number, q, until);
                    return;
                }
                for (AccessibilityWire.Window w : windows) {
                    if (w.focused) {
                        ask(a, task, w.id, q);
                        return;
                    }
                }
                send(a, task, AccessibilityWire.focus(q.seq, -1, List.of()));
            }
            default -> ask(a, task, q.window, q);
        }
    }

    /**
     * Said once, when the first client looks or the last one left, so it
     * is kept for a process that did not attach yet.
     */
    private void listen(String pkg, int pid, int window, boolean on) {
        synchronized (mLock) {
            // Under the lock: a process that attaches after this look makes
            // its entry, and takes what is kept, after it too.
            ProcessRun run = mControl.runs().of(pid);
            if (run == null) {
                mEarly.listen(pkg, pid, window, on);
            } else if (run.key.packageName.equals(pkg)) {
                App a = appLocked(run);
                if (!on) {
                    a.listening.remove(window);
                } else if (!a.listening.containsKey(window)) {
                    a.listening.put(window, new Screen(run.inWindow(window)));
                }
                updateLocked(a);
            } else {
                Slog.w(TAG, "a request of " + pkg + " names the process " + run);
            }
        }
    }

    private static boolean late(long until) {
        return SystemClock.uptimeMillis() >= until;
    }

    private void again(String pkg, int pid, int number, AccessibilityWire.Request q,
            long until) {
        int waiting = mWaiting.getOrDefault(pid, 0);
        if (late(until) || waiting >= MAX_WAITING) {
            return;
        }
        mWaiting.put(pid, waiting + 1);
        handler().postDelayed(() -> {
            if (mWaiting.merge(pid, -1, Integer::sum) <= 0) {
                mWaiting.remove(pid);
            }
            request(pkg, pid, number, q, until);
        }, CONNECT_POLL_MS);
    }

    /**
     * The shown windows in {@code run}, top first, down to one that is modal:
     * Android tells a service no window below it either. Null when
     * {@code all} and one has not registered yet.
     */
    private List<AccessibilityWire.Window> windows(ProcessRun run, boolean all) {
        List<AccessibilityWire.Window> out = new ArrayList<>();
        TaskWindows.Window task = TaskWindows.INSTANCE.get(run);
        if (task == null) {
            return out;
        }
        boolean focused = false;
        for (WindowSession.Shown s : WindowSession.shownWindows(run, task)) {
            Connection c = null;
            synchronized (mLock) {
                for (int i = 0; i < mConnections.size() && c == null; i++) {
                    Connection x = mConnections.valueAt(i);
                    if (x.run.equals(run.process()) && x.window.equals(s.window)) {
                        c = x;
                    }
                }
            }
            if (c == null) {
                if (all) {
                    return null;
                }
                continue;
            }
            AccessibilityWire.Window w = new AccessibilityWire.Window();
            w.id = c.id;
            w.title = s.title;
            w.left = s.frame.left;
            w.top = s.frame.top;
            w.right = s.frame.right;
            w.bottom = s.frame.bottom;
            w.main = s.main;
            w.modal = s.modal && !s.main;
            w.focused = s.focusable && !focused;
            focused |= w.focused;
            out.add(w);
            // The window of an activity that fills the task window covers
            // another one, which is only there while it can be seen through.
            if (w.modal || (s.main && (s.modal || s.covers))) {
                break;
            }
        }
        return out;
    }

    /**
     * Asks the window {@code window}, which answers {@link #mCallback}, for
     * the task window {@code task} it is in.
     */
    private void ask(App a, ProcessRun task, int window, AccessibilityWire.Request q) {
        Connection c;
        int id = 0;
        int flags = FETCH;
        synchronized (mLock) {
            c = mConnections.get(window);
            if (c != null && !c.task().equals(task)) {
                c = null;
            }
            if (c != null) {
                if (a.pending >= MAX_PENDING) {
                    // It does not answer: no answer is what the asker gets too.
                    return;
                }
                a.pending++;
                if (c.alone) {
                    flags &= ~AccessibilityNodeInfo.FLAG_PREFETCH_DESCENDANTS_HYBRID;
                }
                id = mNextInteraction++;
                mPending.put(id, new Pending(a, task, q, window));
            }
            if (mScreenReader) {
                // Views marked for assistive technology only.
                flags |= AccessibilityNodeInfo.FLAG_SERVICE_IS_ACCESSIBILITY_TOOL;
            }
        }
        if (c == null) {
            gone(a, task, window, q);
            return;
        }
        int interaction = id;
        handler().postDelayed(() -> take(interaction), ANSWER_MS);
        try {
            switch (q.op) {
                case AccessibilityWire.NODES -> {
                    find(c, q.node, id, flags);
                    int one = flags & ~AccessibilityNodeInfo.FLAG_PREFETCH_DESCENDANTS_HYBRID;
                    if (one != flags) {
                        Connection to = c;
                        handler().postDelayed(() -> askAlone(to, q.node, interaction, one),
                                ALONE_MS);
                    }
                }
                case AccessibilityWire.FOCUS ->
                        c.connection.findFocus(AccessibilityNodeInfo.ROOT_NODE_ID,
                                AccessibilityNodeInfo.FOCUS_INPUT, null, id, mCallback, flags,
                                Process.myPid(), 0, null, null);
                default -> {
                    Bundle args = new Bundle();
                    int action = action(q, args);
                    c.connection.performAccessibilityAction(q.node, action, args, id, mCallback,
                            flags, Process.myPid(), 0);
                }
            }
        } catch (RemoteException e) {
            if (take(id) != null) {
                gone(a, task, window, q);
            }
        }
    }

    private void find(Connection c, long node, int interaction, int flags)
            throws RemoteException {
        c.connection.findAccessibilityNodeInfoByAccessibilityId(node, null, interaction, mCallback,
                flags, Process.myPid(), 0, null, null, null);
    }

    private void askAlone(Connection c, long node, int interaction, int flags) {
        synchronized (mLock) {
            Pending p = mPending.get(interaction);
            if (p == null) {
                return;
            }
            p.again = true;
        }
        try {
            find(c, node, interaction, flags);
        } catch (RemoteException e) {
            // It ended; the asker stops waiting by itself.
        }
    }

    /** The answer of a window that is not there. */
    private void gone(App a, ProcessRun task, int window, AccessibilityWire.Request q) {
        send(a, task, switch (q.op) {
            case AccessibilityWire.NODES -> AccessibilityWire.nodes(q.seq, window, List.of());
            case AccessibilityWire.FOCUS -> AccessibilityWire.focus(q.seq, -1, List.of());
            default -> AccessibilityWire.acted(q.seq, false);
        });
    }

    private static int action(AccessibilityWire.Request q, Bundle args) {
        return switch (q.action) {
            case AccessibilityWire.CLICK -> AccessibilityNodeInfo.ACTION_CLICK;
            case AccessibilityWire.ACTION_FOCUS -> AccessibilityNodeInfo.ACTION_FOCUS;
            case AccessibilityWire.SCROLL_FORWARD -> AccessibilityNodeInfo.ACTION_SCROLL_FORWARD;
            case AccessibilityWire.SCROLL_BACKWARD -> AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD;
            case AccessibilityWire.SCROLL_UP -> android.R.id.accessibilityActionScrollUp;
            case AccessibilityWire.SCROLL_DOWN -> android.R.id.accessibilityActionScrollDown;
            case AccessibilityWire.SCROLL_LEFT -> android.R.id.accessibilityActionScrollLeft;
            case AccessibilityWire.SCROLL_RIGHT -> android.R.id.accessibilityActionScrollRight;
            case AccessibilityWire.EXPAND -> AccessibilityNodeInfo.ACTION_EXPAND;
            case AccessibilityWire.COLLAPSE -> AccessibilityNodeInfo.ACTION_COLLAPSE;
            case AccessibilityWire.SELECT -> AccessibilityNodeInfo.ACTION_SELECT;
            case AccessibilityWire.SHOW_ON_SCREEN ->
                    android.R.id.accessibilityActionShowOnScreen;
            case AccessibilityWire.SET_TEXT -> {
                args.putCharSequence(
                        AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, q.text);
                yield AccessibilityNodeInfo.ACTION_SET_TEXT;
            }
            case AccessibilityWire.SET_SELECTION -> {
                args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, q.start);
                args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, q.end);
                yield AccessibilityNodeInfo.ACTION_SET_SELECTION;
            }
            case AccessibilityWire.SET_PROGRESS -> {
                args.putFloat(AccessibilityNodeInfo.ACTION_ARGUMENT_PROGRESS_VALUE, q.value);
                yield android.R.id.accessibilityActionSetProgress;
            }
            default -> throw new IllegalArgumentException("action " + q.action);
        };
    }

    private Pending take(int interaction) {
        synchronized (mLock) {
            Pending p = mPending.get(interaction);
            if (p != null) {
                mPending.remove(interaction);
                p.app.pending--;
            }
            return p;
        }
    }

    /**
     * Takes the interaction for an answer that came from {@code uid}: an app
     * cannot answer for another one. {@code act}: whether it is an action's.
     */
    private Pending answered(int interaction, int uid, boolean act) {
        synchronized (mLock) {
            Pending p = mPending.get(interaction);
            if (p == null || p.app.uid != uid
                    || (p.request.op == AccessibilityWire.ACT) != act) {
                return null;
            }
            return take(interaction);
        }
    }

    private final IAccessibilityInteractionConnectionCallback.Stub mCallback =
            new IAccessibilityInteractionConnectionCallback.Stub() {
        @Override
        public void setFindAccessibilityNodeInfoResult(AccessibilityNodeInfo info,
                int interactionId) {
            nodes(info != null ? List.of(info) : List.of(), interactionId);
        }

        @Override
        public void setFindAccessibilityNodeInfosResult(List<AccessibilityNodeInfo> infos,
                int interactionId) {
            nodes(infos != null ? infos : List.of(), interactionId);
        }

        private void nodes(List<AccessibilityNodeInfo> infos, int interactionId) {
            Pending p = answered(interactionId, getCallingUid(), false);
            if (p != null && p.again && infos.size() == 1 && infos.get(0) != null
                    && infos.get(0).getChildCount() > 0) {
                synchronized (mLock) {
                    Connection c = mConnections.get(p.window);
                    if (c != null) {
                        c.alone = true;
                    }
                }
            }
            if (p != null) {
                handler().post(() -> found(p, infos));
            }
        }

        @Override
        public void setPrefetchAccessibilityNodeInfoResult(List<AccessibilityNodeInfo> infos,
                int interactionId) {
            // Not asked for: found nodes come with the asked one.
        }

        @Override
        public void setPerformAccessibilityActionResult(boolean succeeded, int interactionId) {
            Pending p = answered(interactionId, getCallingUid(), true);
            if (p != null) {
                handler().post(() ->
                        send(p.app, p.task, AccessibilityWire.acted(p.request.seq, succeeded)));
            }
        }

        @Override
        public void sendTakeScreenshotOfWindowError(int errorCode, int interactionId) {
        }

        @Override
        public void sendAttachOverlayResult(int result, int interactionId) {
        }
    };

    private void found(Pending p, List<AccessibilityNodeInfo> infos) {
        TaskWindows.Window task = TaskWindows.INSTANCE.get(p.task);
        List<AccessibilityWire.Node> out = new ArrayList<>();
        for (AccessibilityNodeInfo info : infos) {
            if (info == null) {
                if (out.isEmpty()) {
                    // The asked node is not there; what follows is not it.
                    break;
                }
                continue;
            }
            if (out.size() == AccessibilityWire.MAX_NODES) {
                break;
            }
            try {
                out.add(node(info, task));
            } catch (RuntimeException e) {
                Slog.w(TAG, "a node of " + p.app.run + " cannot be read", e);
                if (out.isEmpty()) {
                    break;
                }
            }
        }
        if (p.request.op == AccessibilityWire.FOCUS) {
            send(p.app, p.task, AccessibilityWire.focus(p.request.seq, p.window, out));
        } else {
            send(p.app, p.task, AccessibilityWire.nodes(p.request.seq, p.window, out));
        }
    }

    private static AccessibilityWire.Node node(AccessibilityNodeInfo i, TaskWindows.Window task) {
        AccessibilityWire.Node n = new AccessibilityWire.Node();
        n.id = i.getSourceNodeId();
        n.parent = i.getParentNodeId();
        LongArray children = i.getChildNodeIds();
        if (children != null) {
            n.children = new long[Math.min(children.size(), AccessibilityWire.MAX_CHILDREN)];
            for (int c = 0; c < n.children.length; c++) {
                n.children[c] = children.get(c);
            }
        }
        Rect b = new Rect();
        i.getBoundsInScreen(b);
        if (task != null) {
            b.offset(-task.left, -task.top);
        }
        n.left = b.left;
        n.top = b.top;
        n.right = b.right;
        n.bottom = b.bottom;
        n.flags = flags(i);
        n.actions = actions(i);
        // Which of the two is written depends on a flag of the platform.
        n.checked = Math.max(clamp(i.getChecked(), 2), i.isChecked() ? 1 : 0);
        n.expanded = clamp(i.getExpandedState(), 3);
        n.live = clamp(i.getLiveRegion(), 2);
        n.className = i.getClassName();
        // What an app says of a password goes no further, bullets or not.
        n.text = i.isPassword() ? null : i.getText();
        n.description = i.getContentDescription();
        n.state = i.getStateDescription();
        n.hint = i.getHintText();
        n.error = i.getError();
        n.paneTitle = i.getPaneTitle();
        n.tooltip = i.getTooltipText();
        n.viewId = i.getViewIdResourceName();
        Bundle extras = i.getExtras();
        if (extras != null) {
            // androidx's setRoleDescription, which Android's own service reads.
            n.role = extras.getCharSequence("AccessibilityNodeInfo.roleDescription");
        }
        n.labeledBy = labeledBy(i);
        n.selectionStart = i.getTextSelectionStart();
        n.selectionEnd = i.getTextSelectionEnd();
        AccessibilityNodeInfo.RangeInfo range = i.getRangeInfo();
        if (range != null) {
            n.range = new float[] {range.getMin(), range.getMax(), range.getCurrent()};
        }
        AccessibilityNodeInfo.CollectionInfo collection = i.getCollectionInfo();
        if (collection != null) {
            n.collection = new int[] {collection.getRowCount(), collection.getColumnCount()};
        }
        AccessibilityNodeInfo.CollectionItemInfo item = i.getCollectionItemInfo();
        if (item != null) {
            n.item = new int[] {item.getRowIndex(), item.getRowSpan(), item.getColumnIndex(),
                    item.getColumnSpan()};
        }
        return n;
    }

    private static int clamp(int v, int max) {
        return v < 0 || v > max ? 0 : v;
    }

    private static int flags(AccessibilityNodeInfo i) {
        return bit(i.isCheckable(), AccessibilityWire.CHECKABLE)
                | bit(i.isFocusable(), AccessibilityWire.FOCUSABLE)
                | bit(i.isFocused(), AccessibilityWire.IS_FOCUSED)
                | bit(i.isSelected(), AccessibilityWire.IS_SELECTED)
                | bit(i.isClickable(), AccessibilityWire.CLICKABLE)
                | bit(i.isLongClickable(), AccessibilityWire.LONG_CLICKABLE)
                | bit(i.isEnabled(), AccessibilityWire.ENABLED)
                | bit(i.isPassword(), AccessibilityWire.PASSWORD)
                | bit(i.isScrollable(), AccessibilityWire.SCROLLABLE)
                | bit(i.isVisibleToUser(), AccessibilityWire.VISIBLE)
                | bit(i.isEditable(), AccessibilityWire.EDITABLE)
                | bit(i.canOpenPopup(), AccessibilityWire.OPENS_POPUP)
                | bit(i.isMultiLine(), AccessibilityWire.MULTI_LINE)
                | bit(i.isContentInvalid(), AccessibilityWire.CONTENT_INVALID)
                | bit(i.isScreenReaderFocusable(), AccessibilityWire.SCREEN_READER_FOCUSABLE)
                | bit(i.isShowingHintText(), AccessibilityWire.SHOWING_HINT)
                | bit(i.isHeading(), AccessibilityWire.HEADING)
                | bit(i.isTextSelectable(), AccessibilityWire.TEXT_SELECTABLE)
                | bit(i.isFieldRequired(), AccessibilityWire.REQUIRED)
                | bit(i.isDismissable(), AccessibilityWire.DISMISSABLE);
    }

    private static int bit(boolean on, int bit) {
        return on ? bit : 0;
    }

    /** The wire's bits, in the order of its actions. */
    private static final int[] ACTIONS = {
        AccessibilityNodeInfo.ACTION_CLICK,
        AccessibilityNodeInfo.ACTION_FOCUS,
        AccessibilityNodeInfo.ACTION_SCROLL_FORWARD,
        AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD,
        android.R.id.accessibilityActionScrollUp,
        android.R.id.accessibilityActionScrollDown,
        android.R.id.accessibilityActionScrollLeft,
        android.R.id.accessibilityActionScrollRight,
        AccessibilityNodeInfo.ACTION_SET_TEXT,
        AccessibilityNodeInfo.ACTION_SET_SELECTION,
        AccessibilityNodeInfo.ACTION_EXPAND,
        AccessibilityNodeInfo.ACTION_COLLAPSE,
        AccessibilityNodeInfo.ACTION_SELECT,
        android.R.id.accessibilityActionShowOnScreen,
        android.R.id.accessibilityActionSetProgress,
        AccessibilityNodeInfo.ACTION_DISMISS,
    };

    private static int actions(AccessibilityNodeInfo i) {
        int bits = 0;
        for (AccessibilityNodeInfo.AccessibilityAction a : i.getActionList()) {
            for (int k = 0; k < ACTIONS.length; k++) {
                if (a.getId() == ACTIONS[k]) {
                    bits |= 1 << k;
                }
            }
        }
        return bits;
    }

    private static java.lang.reflect.Field labeledByField(String name) {
        try {
            java.lang.reflect.Field f =
                    AccessibilityNodeInfo.class.getDeclaredField(name);
            f.setAccessible(true);
            return f;
        } catch (ReflectiveOperationException e) {
            Slog.w(TAG, "labels of nodes are not read", e);
            return null;
        }
    }

    /** The id of the node that labels it, without asking the app for that node. */
    private static long labeledBy(AccessibilityNodeInfo i) {
        try {
            // Which of the two is written depends on a flag of the platform.
            LongArray ids = LABELED_BY_LIST != null ? (LongArray) LABELED_BY_LIST.get(i) : null;
            if (ids != null && ids.size() > 0) {
                return ids.get(0);
            }
            long id = LABELED_BY != null ? LABELED_BY.getLong(i) : 0;
            return id == AccessibilityNodeInfo.UNDEFINED_NODE_ID ? 0 : id;
        } catch (IllegalAccessException e) {
            return 0;
        }
    }

    // Events.

    /** An event of an app of {@code uid}; the call does not say which process. */
    void event(AccessibilityEvent e, int uid) {
        if (e == null) {
            return;
        }
        int type = e.getEventType();
        boolean said = type == AccessibilityEvent.TYPE_ANNOUNCEMENT
                || type == AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED;
        ProcessRun front = said ? front(uid) : null;
        synchronized (mLock) {
            if (e.isAccessibilityDataSensitive() && !mScreenReader) {
                // Of a view whose node is not told either (ask).
                return;
            }
            App a = null;
            Screen s = null;
            Connection c = mConnections.get(e.getWindowId());
            if (c != null && c.uid == uid) {
                a = mApps.get(c.run.pid);
                s = a != null && a.run.equals(c.run) ? a.listening.get(c.task().window) : null;
            } else if (said) {
                // Said by no view (AccessibilityManager's events, a toast).
                for (App x : mApps.values()) {
                    if (x.uid != uid) {
                        continue;
                    }
                    // Once, in the window the user is in when there is one.
                    for (Screen y : x.listening.values()) {
                        if (s == null || y.run.equals(front)) {
                            a = x;
                            s = y;
                        }
                    }
                }
            }
            if (s == null) {
                return;
            }
            int window = c != null && c.uid == uid ? c.id : -1;
            long node = e.getSourceNodeId();
            switch (type) {
                case AccessibilityEvent.TYPE_VIEW_FOCUSED ->
                        tellLocked(a, s, AccessibilityWire.FOCUSED, window, node, null);
                case AccessibilityEvent.TYPE_VIEW_SELECTED ->
                        tellLocked(a, s, AccessibilityWire.SELECTED, window, node, null);
                case AccessibilityEvent.TYPE_VIEW_CLICKED ->
                        tellLocked(a, s, AccessibilityWire.CLICKED, window, node, null);
                case AccessibilityEvent.TYPE_ANNOUNCEMENT ->
                        tellLocked(a, s, AccessibilityWire.ANNOUNCEMENT, window, node, words(e));
                case AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED -> {
                    // A notification is Windows' own and is read there.
                    if (!(e.getParcelableData() instanceof android.app.Notification)) {
                        tellLocked(a, s, AccessibilityWire.ANNOUNCEMENT, window, node, words(e));
                    }
                }
                case AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED ->
                        changeLocked(s, new Change(AccessibilityWire.TEXT, window, node));
                case AccessibilityEvent.TYPE_VIEW_TEXT_SELECTION_CHANGED ->
                        changeLocked(s, new Change(AccessibilityWire.SELECTION, window, node));
                case AccessibilityEvent.TYPE_VIEW_SCROLLED ->
                        changeLocked(s, new Change(AccessibilityWire.SCROLLED, window, node));
                case AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED ->
                        changeLocked(s, new Change(AccessibilityWire.CONTENT, window, node));
                case AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED -> {
                    if (e.getContentChangeTypes() != 0) {
                        // A pane of the window came or went.
                        changeLocked(s, new Change(AccessibilityWire.CONTENT, window, node));
                    } else {
                        changeLocked(s, new Change(AccessibilityWire.WINDOWS_CHANGED, -1, 0));
                    }
                }
                default -> { }
            }
        }
    }

    /**
     * The task window of {@code uid} that somebody listens to and the user is
     * in, or null. Not with the lock held: the control channel calls here
     * with its own.
     */
    private ProcessRun front(int uid) {
        List<ProcessRun> heard = new ArrayList<>();
        synchronized (mLock) {
            for (App x : mApps.values()) {
                if (x.uid == uid) {
                    for (Screen y : x.listening.values()) {
                        heard.add(y.run);
                    }
                }
            }
        }
        for (ProcessRun run : heard) {
            if (mControl.windowState(run) == Lifecycle.Window.FOCUSED) {
                return run;
            }
        }
        return null;
    }

    private static CharSequence words(AccessibilityEvent e) {
        StringBuilder b = new StringBuilder();
        for (CharSequence s : e.getText()) {
            if (s != null && s.length() > 0 && b.length() < AccessibilityWire.MAX_STRING) {
                b.append(b.length() > 0 ? " " : "")
                        .append(AccessibilityWire.cut(s, AccessibilityWire.MAX_STRING));
            }
        }
        if (b.length() == 0 && e.getContentDescription() != null) {
            b.append(AccessibilityWire.cut(e.getContentDescription(),
                    AccessibilityWire.MAX_STRING));
        }
        return b;
    }

    /** Told at once, after the changes that were before it. */
    private void tellLocked(App a, Screen s, int kind, int window, long node, CharSequence text) {
        if (s.told >= MAX_TOLD) {
            return;
        }
        flushLocked(s);
        s.told++;
        byte[] update = AccessibilityWire.event(kind, window, node, text);
        handler().post(() -> {
            synchronized (mLock) {
                s.told--;
            }
            send(a, s.run, update);
        });
    }

    private void changeLocked(Screen s, Change c) {
        if (s.changes.size() >= MAX_CHANGED && !s.changes.containsKey(c)) {
            // Too many to name: all of the window.
            List<Integer> windows = new ArrayList<>();
            for (Change x : s.changes.keySet()) {
                if (!windows.contains(x.window) && windows.size() < MAX_CHANGED / 2) {
                    windows.add(x.window);
                }
            }
            s.changes.clear();
            for (int w : windows) {
                s.changes.put(new Change(AccessibilityWire.CONTENT, w,
                        AccessibilityNodeInfo.ROOT_NODE_ID), true);
            }
        }
        s.changes.put(c, true);
        if (!s.flushing) {
            s.flushing = true;
            handler().postDelayed(() -> {
                synchronized (mLock) {
                    s.flushing = false;
                    flushLocked(s);
                }
            }, EVENTS_MS);
        }
    }

    private void flushLocked(Screen s) {
        App a = mApps.get(s.run.pid);
        if (a == null || a.listening.get(s.run.window) != s) {
            // Nobody listens any more.
            s.changes.clear();
            return;
        }
        for (Change c : s.changes.keySet()) {
            byte[] update = AccessibilityWire.event(c.kind, c.window, c.node, null);
            handler().post(() -> send(a, s.run, update));
        }
        s.changes.clear();
    }

    /** On the handler's thread, so updates go in their order. */
    private void send(App a, ProcessRun task, byte[] update) {
        Broker b = Broker.get(0);
        if (b == null) {
            return;
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.ACCESSIBILITY_UPDATE,
                new BrokerCodec.Caller(a.uid, a.run.key.packageName, a.run.pid));
        m.window = task.window;
        m.data = update;
        try {
            b.post(m);
        } catch (IOException e) {
            Slog.w(TAG, "an update of " + task + " was not sent: " + e.getMessage());
        }
    }
}
