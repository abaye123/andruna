package org.andruna.server;

import android.content.ClipData;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;

import android.os.RemoteException;
import android.util.Slog;
import android.view.IWindow;
import android.view.IWindowFocusObserver;
import android.view.IWindowId;
import android.view.IWindowSession;
import android.view.InputChannel;
import android.view.InsetsSource;
import android.view.InsetsState;
import android.view.SurfaceControl;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.view.WindowManagerGlobal;
import android.view.WindowRelayoutResult;
import android.view.inputmethod.ImeTracker;
import android.window.OnBackInvokedCallbackInfo;

import org.andruna.server.gen.UnsupportedIWindowSession;

import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * One app process's window session (ADR 0085). A window of a package with a
 * task window (sysd's {@code window} line, {@link TaskWindows}) gets that
 * window's frame, with no insets (the title bar is above it, ADR 0163) but
 * for Windows' touch keyboard ({@link TouchKeyboard}, ADR 0271) and,
 * when visible, a
 * SurfaceControl naming the compositor surface sysd handed to the app's
 * process; the app's Andruna view natives make its Surface from that id, so
 * HWUI draws into the task window. Its input channel is the task window's
 * InputChannel from sysd's compositor (ADR 0086).
 *
 * <p>A package without a task window is headless: its windows get the
 * display's frame and no surface, which is what ViewRootImpl sees for a
 * window the system does not show; it lays out and does not draw.
 *
 * <p>When sysd reports a new frame for the task window (a resize, a move,
 * another monitor), the window drawing into it gets {@code IWindow.resized}
 * with the new frames, insets and configuration; ViewRootImpl relayouts
 * and draws at the new size into the same compositor surface.
 *
 * <p>Implemented: addToDisplay, addToDisplayAsUser, relayout, relayoutAsync,
 * finishDrawing, remove, setOnBackInvokedCallbackInfo, onRectangleOnScreenRequested
 * (nothing acts on it); for drags from Windows (ADR 0241) and an app's own
 * (ADR 0274) performDrag, cancelDragAndDrop, reportDropResult,
 * dragRecipientEntered and dragRecipientExited; getWindowId;
 * updateRequestedVisibleTypes (the touch keyboard, no bars). Other methods: Android's
 * unsupported path.
 */
public final class WindowSession extends UnsupportedIWindowSession
        implements TaskWindows.Resizer {
    private static final String TAG = "AndrunaWindowSession";

    /**
     * SurfaceControl metadata keys that carry the compositor surface id in
     * Andruna's SurfaceControl natives (aosp/guest/view, ADR 0085): the low
     * and high 32 bits. Outside Android's METADATA_* range.
     */
    public static final int METADATA_ANDRUNA_SURFACE_LOW = 0x414e0001;
    public static final int METADATA_ANDRUNA_SURFACE_HIGH = 0x414e0002;

    /** How long relayout waits for sysd's surface of another window. */
    private static final long SURFACE_WAIT_MS = 2000;

    private final android.view.WindowLayout mLayout = new android.view.WindowLayout();

    /** How long addToDisplay waits for sysd's InputChannel. */
    private static final long INPUT_CHANNEL_WAIT_MS = 5000;

    private final Control.DisplaySpec mDisplay;
    private final Control mControl;
    private final TaskWindows mWindows;
    private final Coverage mCoverage;
    /** Drags over apps' windows, or null (none reach this session). */
    private final DragDrop mDrags;

    /** What the session knows of each added window (by its IWindow). */
    private static final class State {
        /** The process and task window it is in; null for the system server's own. */
        final ProcessRun run;
        final String packageName;
        /** Whose window it is: a oneway call has a uid but no process id. */
        final int uid;
        /** The app's window (ViewRootImpl's W). */
        IWindow window;
        /** The window type (WindowManager.LayoutParams.type). */
        int type;
        CharSequence title;
        /** The surface id the window got last, or -1. */
        long surface = -1;
        boolean drawnReported;
        /** It takes no touches; not modal: only those inside its frame. */
        boolean untouchable;
        boolean modal;
        /** The window's frame in display pixels, once laid out. */
        Rect frame;
        /** A surface of its own (another window of the task, ADR 0108), or -1. */
        volatile long child = -1;
        /** That surface's frame relative to the task window. */
        Rect childFrame;
        /** Its surface gets another size: frames until then may have the old one. */
        boolean sizing;
        /** The dim behind it sysd was told (per mille), or -1. */
        int dim = -1;
        /**
         * What it was laid out with last (its attributes and requested
         * size), to lay it out again when the task window's frame changes.
         */
        WindowManager.LayoutParams attrs;
        int requestedWidth;
        int requestedHeight;
        int z;
        /** Its own InputChannel's id (ADR 0108), or -1. */
        long input = -1;
        /**
         * The activity it belongs to, by its token: its window, a dialog of
         * it, or a popup in one of these. Another token, or null, else.
         */
        IBinder owner;
        /** {@link #owner} is an activity. */
        boolean ofActivity;
        /** An activity's window: the activity, and its channel ({@link InputFocus}). */
        IBinder activity;
        long main = -1;
        /** The frame and flags its channel is placed with; null while it is not. */
        Rect inputFrame;
        int inputFlags;
        /** Those it has while its activity is the topmost one; null: it takes no input. */
        Rect wantedFrame;
        int wantedFlags;
        /**
         * The SurfaceControl relayout returns for the surface, kept while
         * the surface stays, so the app's layers parented to it (a
         * SurfaceView's, ADR 0120) keep their parent, as with
         * WindowManagerService's window surface.
         */
        SurfaceControl control;
        long controlSurface = -1;
        int controlWidth;
        int controlHeight;
        /** What getWindowId gives, the same object for the window's life; null until asked. */
        IWindowId id;

        State(ProcessRun run, int uid) {
            this.run = run;
            this.uid = uid;
            this.packageName = run != null ? run.key.packageName : null;
        }

        /** An activity's window, not a dialog or popup of one. */
        boolean isActivity() {
            return type == WindowManager.LayoutParams.TYPE_BASE_APPLICATION;
        }
    }

    /** Every session's windows (one session per app process), by IWindow. */
    private static final Map<IBinder, State> mStates = new HashMap<>();

    /** Which activity's window has the focus in each task window. */
    static final InputFocus<IBinder> INPUT_FOCUS = new InputFocus<>(Control::reply);

    /** Which processes have a FLAG_SECURE window, for sysd (ADR 0261). */
    private static final SecureWindows sSecure = new SecureWindows(Control::reply);

    WindowSession(Control.DisplaySpec display, Control control, TaskWindows windows,
            DragDrop drags) {
        mDrags = drags;
        mDisplay = display;
        mControl = control;
        mWindows = windows;
        mCoverage = new Coverage("window.session", getClass(), IWindowSession.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** The calling app process, or null for the system server itself. */
    private ProcessRun callingRun() {
        return mControl.runs().of(Binder.getCallingPid());
    }

    /** The process and window of an activity, by its token; null for another token. */
    private static volatile java.util.function.Function<IBinder, ProcessRun> sActivityWindows =
            token -> null;

    static void setActivityWindows(java.util.function.Function<IBinder, ProcessRun> windows) {
        sActivityWindows = windows;
    }

    /** An activity's place among those of its window, by its token; null for another token. */
    private static volatile java.util.function.Function<IBinder, ActivityOrder<IBinder>>
            sActivityOrder = token -> null;

    static void setActivityOrder(
            java.util.function.Function<IBinder, ActivityOrder<IBinder>> order) {
        sActivityOrder = order;
    }

    /**
     * Whether the activity's window {@code s} may have the main surface, the
     * lowest one: a dialog of an activity below counts as one of its windows
     * (it stays while that one is stopped).
     */
    private static boolean mayTakeMain(State s) {
        ActivityOrder<IBinder> order = s.owner != null ? sActivityOrder.apply(s.owner) : null;
        if (order == null) {
            return true;
        }
        boolean shownBelow = false;
        synchronized (mStates) {
            for (State o : mStates.values()) {
                shownBelow |= o.child >= 0 && s.run.equals(o.run) && order.below.contains(o.owner);
            }
        }
        return order.mayTakeMain(shownBelow);
    }

    /**
     * The z order of a window that gets a surface of its own: above the
     * others, but below those of the activities above its own, and an
     * activity's window below its dialogs (one shown in onCreate is there
     * first). Not under this session's locks: it asks for the activities.
     */
    private int zFor(State s) {
        ActivityOrder<IBinder> order = s.owner != null ? sActivityOrder.apply(s.owner) : null;
        if (order != null) {
            synchronized (mStates) {
                int above = Integer.MAX_VALUE;
                for (State o : mStates.values()) {
                    if (o.child >= 0 && s.run.equals(o.run) && (order.above.contains(o.owner)
                            || (s.isActivity() && !o.isActivity() && s.owner.equals(o.owner)))) {
                        above = Math.min(above, o.z);
                    }
                }
                if (above != Integer.MAX_VALUE) {
                    int under = 0;
                    for (State o : mStates.values()) {
                        if (o.child >= 0 && s.run.equals(o.run) && o.z < above) {
                            under = Math.max(under, o.z);
                        }
                    }
                    return ActivityOrder.between(under, above);
                }
            }
        }
        return mWindows.nextZ(s.run);
    }

    /**
     * The task window a new window of the caller goes to: its activity's (the
     * token of an activity's windows and dialogs), its parent window's (the
     * token of a popup), else the first one of the process.
     */
    private ProcessRun runFor(WindowManager.LayoutParams attrs) {
        ProcessRun run = callingRun();
        if (run == null || attrs == null) {
            return run;
        }
        if (attrs.token != null) {
            State parent;
            synchronized (mStates) {
                parent = mStates.get(attrs.token);
            }
            ProcessRun in = parent != null ? parent.run : sActivityWindows.apply(attrs.token);
            if (in != null && in.process().equals(run)) {
                return in;
            }
        }
        TaskWindows.Window first = mWindows.of(run.pid);
        return first != null && first.run.process().equals(run) ? first.run : run;
    }

    /** The task window of the caller's window {@code token}, or null. */
    static TaskWindows.Window taskOf(IBinder token) {
        State s;
        synchronized (mStates) {
            s = mStates.get(token);
        }
        return s != null ? TaskWindows.INSTANCE.get(s.run) : null;
    }

    /** The number of the task window the app's window {@code token} is in, or null. */
    static ProcessRun taskWindowOf(IBinder token) {
        synchronized (mStates) {
            State s = mStates.get(token);
            return s != null ? s.run : null;
        }
    }

    /** {@code run} ended: nothing is kept for it. */
    static void processEnded(ProcessRun run) {
        sSecure.ended(run.process().words());
        KEYBOARD.ended(run);
    }

    /** The touch keyboard at the apps' task windows (ADR 0271), by IWindow. */
    static final TouchKeyboard<IBinder> KEYBOARD = new TouchKeyboard<>(
            new TouchKeyboard.Host<IBinder>() {
                @Override
                public void send(String line) {
                    Control.reply(line);
                }

                @Override
                public void request(IBinder window, boolean visible) {
                    requestIme(window, visible);
                }

                @Override
                public void insets(ProcessRun run) {
                    TaskWindows.INSTANCE.insetsChanged(run);
                }

                @Override
                public IBinder focused(ProcessRun run) {
                    // Of this process alone: another one of the package has
                    // a task window of its own.
                    State top = null;
                    synchronized (mStates) {
                        for (State s : mStates.values()) {
                            boolean focusable = s.attrs == null || (s.attrs.flags
                                    & WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0;
                            if (run.equals(s.run) && s.window != null && s.surface >= 0
                                    && focusable && (top == null || layer(s) > layer(top))) {
                                top = s;
                            }
                        }
                    }
                    return top == null ? null : top.window.asBinder();
                }
            });

    /** Changes what the window itself asks for: the framework reports only changes of it. */
    private static void requestIme(IBinder window, boolean visible) {
        IWindow w = IWindow.Stub.asInterface(window);
        try {
            if (visible) {
                w.showInsets(WindowInsets.Type.ime(), null);
            } else {
                w.hideInsets(WindowInsets.Type.ime(), null);
            }
        } catch (RemoteException e) {
            Slog.w(TAG, "keyboard request not changed", e);
        }
    }

    /**
     * What the window asks to be shown: only the keyboard is there to show
     * or hide, the task window has no system bars (ADR 0163).
     */
    @Override
    public void updateRequestedVisibleTypes(IWindow window, int requestedVisibleTypes,
            ImeTracker.Token imeStatsToken) {
        State s;
        synchronized (mStates) {
            s = window != null ? mStates.get(window.asBinder()) : null;
        }
        // Oneway: there is nobody to throw to.
        if (s != null && s.uid == Binder.getCallingUid()) {
            requestedTypes(s, window.asBinder(), requestedVisibleTypes);
        }
    }

    private void requestedTypes(State s, IBinder token, int types) {
        boolean ime = (types & WindowInsets.Type.ime()) != 0;
        if (taskWindow(s) != null) {
            KEYBOARD.requested(s.run, token, ime);
        } else if (ime) {
            // Headless: no keyboard comes.
            requestIme(token, false);
        }
    }

    /**
     * The frame of the window {@code token} (an IWindow) of
     * {@code packageName} in display pixels; null when it has none.
     */
    static Rect frameOf(IBinder token, String packageName) {
        synchronized (mStates) {
            State s = mStates.get(token);
            return s == null || s.frame == null || !packageName.equals(s.packageName) ? null
                    : new Rect(s.frame);
        }
    }

    /**
     * The shown windows in the task window {@code window}, top first,
     * relative to it, for a drag over them.
     */
    static List<DragTargets.Window<IBinder>> dropWindows(ProcessRun window) {
        TaskWindows.Window task = TaskWindows.INSTANCE.current(window);
        List<State> shown = new java.util.ArrayList<>();
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (task != null && task.run.equals(s.run) && s.window != null
                        && s.surface >= 0 && s.frame != null) {
                    shown.add(s);
                }
            }
        }
        shown.sort(java.util.Comparator.comparingInt(WindowSession::layer).reversed());
        List<DragTargets.Window<IBinder>> out = new java.util.ArrayList<>();
        for (State s : shown) {
            Rect f = new Rect(s.frame);
            f.offset(-task.left, -task.top);
            out.add(new DragTargets.Window<>(s.window.asBinder(), f.left, f.top, f.right,
                    f.bottom, s.untouchable, s.modal));
        }
        return out;
    }

    /** A shown window, for the accessibility service. */
    static final class Shown {
        final IBinder window;
        final CharSequence title;
        /** Relative to the task window. */
        final Rect frame;
        final boolean main;
        final boolean modal;
        /** It fills the task window. */
        final boolean covers;
        final boolean focusable;

        /** {@code main}: it is the topmost activity's window. */
        Shown(State s, TaskWindows.Window task, boolean main) {
            window = s.window.asBinder();
            title = s.title;
            frame = new Rect(s.frame);
            frame.offset(-task.left, -task.top);
            this.main = main;
            modal = s.modal;
            covers = frame.contains(0, 0, task.width, task.height);
            focusable = s.attrs == null
                    || (s.attrs.flags & WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0;
        }
    }

    /** The shown windows of {@code run} in its task window {@code task}, top first. */
    static List<Shown> shownWindows(ProcessRun run, TaskWindows.Window task) {
        List<State> shown = new java.util.ArrayList<>();
        List<Shown> out = new java.util.ArrayList<>();
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (run.equals(s.run) && s.window != null && s.surface >= 0 && s.frame != null) {
                    shown.add(s);
                }
            }
            shown.sort(java.util.Comparator.comparingInt((State s) -> s.child >= 0 ? s.z : -1)
                    .reversed());
            boolean main = false;
            for (State s : shown) {
                out.add(new Shown(s, task, !main && s.isActivity()));
                main |= s.isActivity();
            }
        }
        return out;
    }

    /**
     * The window's identity (View.getWindowId): transitions compare it to
     * see whether two views share a window, without a null check. Focus
     * observers are not told of changes (docs/plan/quality-debt.md).
     */
    @Override
    public IWindowId getWindowId(IBinder window) {
        synchronized (mStates) {
            State s = mStates.get(window);
            if (s == null) {
                return null;
            }
            if (s.id == null) {
                s.id = new IWindowId.Stub() {
                    @Override
                    public void registerFocusObserver(IWindowFocusObserver observer) {
                    }

                    @Override
                    public void unregisterFocusObserver(IWindowFocusObserver observer) {
                    }

                    @Override
                    public boolean isFocused() {
                        return s.run != null
                                && mControl.windowState(s.run) == Lifecycle.Window.FOCUSED
                                && takesKeys(s);
                    }
                };
            }
            return s.id;
        }
    }

    /** Whether {@code window} is the topmost shown window of its task that takes keys. */
    private static boolean takesKeys(State window) {
        State top = null;
        synchronized (mStates) {
            for (State s : mStates.values()) {
                boolean focusable = s.attrs == null
                        || (s.attrs.flags & WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0;
                if (s.surface >= 0 && focusable && window.run != null && s.run != null
                        && window.run.equals(s.run)
                        && (top == null || layer(s) > layer(top))) {
                    top = s;
                }
            }
        }
        return top == window;
    }

    /** A window's place in its task: the activity's window is below the others. */
    private static int layer(State s) {
        return s.child >= 0 ? s.z : -1;
    }

    /** The task window of the caller's window {@code window}; an exception when it is not one. */
    private ProcessRun ownWindow(IWindow window) {
        State s;
        synchronized (mStates) {
            s = window != null ? mStates.get(window.asBinder()) : null;
        }
        if (s == null || s.run == null || s.uid != Binder.getCallingUid()) {
            throw new IllegalArgumentException("not a window of the caller");
        }
        return s.run;
    }

    /**
     * The compositor takes over the picture: it stays when the app lets go
     * of its surface, which View does as soon as this returns. A drag by an
     * accessibility action has no pointer and no picture; there is none.
     */
    @Override
    public IBinder performDrag(IWindow window, int flags, SurfaceControl surface,
            int touchSource, int touchDeviceId, int touchPointerId, float touchX, float touchY,
            float thumbCenterX, float thumbCenterY, ClipData data) {
        ProcessRun task = ownWindow(window);
        if (mDrags == null || surface == null) {
            return null;
        }
        int shadow = surface.getLayerId();
        surface.release();
        return mDrags.perform(task, Binder.getCallingUid(), window.asBinder(), flags,
                touchDeviceId, touchPointerId, shadow, thumbCenterX, thumbCenterY, data);
    }

    @Override
    public void cancelDragAndDrop(IBinder dragToken, boolean skipAnimation) {
        // A one-way call: it says the uid, not the process.
        if (mDrags != null) {
            mDrags.cancel(Binder.getCallingUid(), dragToken);
        }
    }

    @Override
    public void reportDropResult(IWindow window, boolean consumed) {
        if (mDrags != null) {
            mDrags.dropResult(ownWindow(window), window.asBinder(), consumed);
        }
    }

    @Override
    public void dragRecipientEntered(IWindow window) {
        if (mDrags != null) {
            mDrags.recipient(ownWindow(window), window.asBinder(), true);
        }
    }

    @Override
    public void dragRecipientExited(IWindow window) {
        if (mDrags != null) {
            mDrags.recipient(ownWindow(window), window.asBinder(), false);
        }
    }

    /** The window's attributes came: whether it is secure (null attributes: unchanged). */
    private static void secureFlag(State s, IBinder token, WindowManager.LayoutParams attrs) {
        if (attrs != null && s.run != null) {
            sSecure.set(s.run.process().words(), token,
                    (attrs.flags & WindowManager.LayoutParams.FLAG_SECURE) != 0);
        }
    }

    private TaskWindows.Window taskWindow(State s) {
        return s == null ? null : mWindows.get(s.run);
    }

    /**
     * The view hierarchy of every window of {@code packageName}, as
     * ViewDebug's DUMP command writes it (ViewRootImpl's executeCommand),
     * for the app sweep's scripts in a test instance. Each window's dump
     * starts with a line {@code #window <left> <top> <main|child> <title>}
     * (its frame's corner on the display). Null when the package has no
     * window.
     */
    /** Whether a dump file ends with ViewDebug's "DONE." line. */
    private static boolean endsWithDone(java.io.File f) {
        try (java.io.RandomAccessFile r = new java.io.RandomAccessFile(f, "r")) {
            long n = r.length();
            if (n < 6) {
                return false;
            }
            byte[] b = new byte[(int) Math.min(16, n)];
            r.seek(n - b.length);
            r.readFully(b);
            return new String(b, java.nio.charset.StandardCharsets.US_ASCII).trim()
                    .endsWith("DONE.");
        } catch (java.io.IOException e) {
            return false;
        }
    }
    static String dumpViews(String packageName, long timeoutMs) {
        java.util.List<State> windows = new java.util.ArrayList<>();
        synchronized (mStates) {
            for (State s : mStates.values()) {
                // Shown windows only: a hidden dialog's views are not on
                // screen and take no touches.
                if (packageName.equals(s.packageName) && s.window != null
                        && (s.type == WindowManager.LayoutParams.TYPE_BASE_APPLICATION
                                || s.child >= 0)) {
                    windows.add(s);
                }
            }
        }
        // In drawing order, bottom first: the activity's window, then the
        // further windows by their z order.
        windows.sort(java.util.Comparator.comparingInt(WindowSession::layer));
        if (windows.isEmpty()) {
            return null;
        }
        StringBuilder out = new StringBuilder();
        for (State s : windows) {
            // The window's frame on the display (the harness places it
            // relative to the activity's window), and whether it is the
            // activity's window.
            Rect fr = s.frame != null ? s.frame : new Rect();
            boolean main = s.type == WindowManager.LayoutParams.TYPE_BASE_APPLICATION;
            out.append("#window ").append(fr.left).append(' ').append(fr.top).append(' ')
                    .append(main ? "main" : "child").append(' ').append(s.title).append('\n');
            // A file, not a pipe: the app's end must be a descriptor with a
            // Windows handle behind it to cross Binder. The app writes it
            // and closes it (executeCommand is one-way); the size settles.
            java.io.File f = new java.io.File("/data/system/andruna-views-"
                    + System.nanoTime() + ".txt");
            try {
                f.getParentFile().mkdirs();
                android.os.ParcelFileDescriptor pfd = android.os.ParcelFileDescriptor.open(f,
                        android.os.ParcelFileDescriptor.MODE_READ_WRITE
                                | android.os.ParcelFileDescriptor.MODE_CREATE
                                | android.os.ParcelFileDescriptor.MODE_TRUNCATE);
                s.window.executeCommand("DUMP", "-1", pfd);
                pfd.close();
                long end = System.currentTimeMillis() + timeoutMs;
                long last = -1;
                long stableSince = System.currentTimeMillis();
                // ViewDebug ends a complete dump with "DONE."; a window
                // whose thread is busy writes it late. Without it the
                // window's part is marked incomplete for the harness.
                boolean complete = false;
                while (System.currentTimeMillis() < end) {
                    long len = f.length();
                    if (len != last) {
                        last = len;
                        stableSince = System.currentTimeMillis();
                    } else if (len > 0 && System.currentTimeMillis() - stableSince > 100
                            && endsWithDone(f)) {
                        complete = true;
                        break;
                    }
                    Thread.sleep(50);
                }
                if (!complete) {
                    out.append("#incomplete\n");
                }
                out.append(new String(java.nio.file.Files.readAllBytes(f.toPath()),
                        java.nio.charset.StandardCharsets.UTF_8));            } catch (Exception e) {
                Slog.w(TAG, "cannot dump the views of " + s.title, e);
                out.append("#error ").append(e).append('\n');
            } finally {
                f.delete();
            }
        }
        return out.toString();
    }
    private Rect displayRect() {
        return new Rect(0, 0, mDisplay.width, mDisplay.height);
    }

    /** Frames, insets and configuration of a window (headless: the display's). */
    private void fill(WindowRelayoutResult r, TaskWindows.Window w) {
        if (r == null) {
            return;
        }
        Rect display = displayRect();
        Rect frame = w == null ? display
                : new Rect(w.left, w.top, w.left + w.width, w.top + w.height);
        if (r.frames != null) {
            r.frames.frame.set(frame);
            // The part of the display the window may use, as computeFrames
            // has it for a window in a task: popups are placed inside it.
            r.frames.displayFrame.set(frame);
            r.frames.parentFrame.set(frame);
            r.frames.compatScale = 1f;
        }
        if (r.insetsState != null) {
            InsetsState state = r.insetsState;
            state.set(new InsetsState(), true);
            // Of a task window the app's screen is the window (ADR 0279).
            state.setDisplayFrame(frame);
            // No sources: the task window's title bar and bottom bar are
            // outside the app's window, as a desktop program's frame is
            // (ADR 0163), so it has no caption bar, status bar or
            // navigation bar insets. But the touch keyboard may be over
            // it (ADR 0271); a floating one shows and covers nothing.
            TouchKeyboard.Cover k = w != null ? KEYBOARD.cover(w.run)
                    : TouchKeyboard.Cover.HIDDEN;
            if (k.visible) {
                InsetsSource ime = state.getOrCreateSource(InsetsSource.ID_IME,
                        WindowInsets.Type.ime());
                ime.setFrame(frame.left, k.top(frame.top, frame.bottom), frame.right,
                        frame.bottom);
                ime.setVisible(true);
            }
        }
        if (r.mergedConfiguration != null) {
            // The configuration activities of the task window get (ADR
            // 0088): the configuration its process has, which may be that
            // of another window (ADR 0279), and the task window's own
            // as the override, as ActivityTaskManagerService
            // launches them, with the app's own locales; headless: the
            // display's. Of the window the process follows, the override
            // its configuration is made from: the newest report of the
            // window may not have gone to the process yet.
            String pkg = w != null ? w.packageName : null;
            Control.DisplaySpec d = w != null ? mControl.displayFor(w.run) : mDisplay;
            ActivityTaskManagerService.Given given = w != null
                    ? ActivityTaskManagerService.givenConfiguration(w.run.pid) : null;
            boolean followed = given != null && w.run.equals(given.window);
            r.mergedConfiguration.setConfiguration(
                    given != null ? given.process
                            : LocaleManagerService.globalConfiguration(d, pkg),
                    followed ? given.override : LocaleManagerService.overrideConfiguration(
                            w != null ? mControl.taskConfig(w.run) : null, pkg));
        }
    }

    @Override
    public int addToDisplay(IWindow window, WindowManager.LayoutParams attrs, int viewVisibility,
            int layerStackId, int requestedVisibleTypes, InputChannel outInputChannel,
            WindowRelayoutResult result) {
        return addToDisplayAsUser(window, attrs, viewVisibility, layerStackId, 0,
                requestedVisibleTypes, outInputChannel, result);
    }

    @Override
    public int addToDisplayAsUser(IWindow window, WindowManager.LayoutParams attrs,
            int viewVisibility, int layerStackId, int userId, int requestedVisibleTypes,
            InputChannel outInputChannel, WindowRelayoutResult result) {
        State s = new State(runFor(attrs), Binder.getCallingUid());
        s.window = window;
        s.type = attrs != null ? attrs.type : 0;
        s.title = attrs != null ? attrs.getTitle() : null;
        boolean activity = attrs != null && attrs.token != null
                && sActivityWindows.apply(attrs.token) != null;
        synchronized (mStates) {
            State parent = attrs != null ? mStates.get(attrs.token) : null;
            s.owner = parent != null ? parent.owner : attrs != null ? attrs.token : null;
            s.ofActivity = parent != null ? parent.ofActivity : activity;
            mStates.put(window.asBinder(), s);
        }
        secureFlag(s, window.asBinder(), attrs);
        // The window goes with its process, as WindowState's death
        // recipient removes it: the states are shared by all sessions.
        IBinder token = window.asBinder();
        try {
            token.linkToDeath(() -> remove(token), 0);
        } catch (RemoteException e) {
            remove(token);
            return WindowManagerGlobal.ADD_APP_EXITING;
        }
        TaskWindows.Window w = taskWindow(s);
        requestedTypes(s, token, requestedVisibleTypes);
        if (outInputChannel != null) {
            inputChannel(s, w, attrs, outInputChannel);
        }
        fill(result, w);
        Slog.i(TAG, "window added: " + s.title + " (" + s.run + ", "
                + (w != null ? "task window " + w : "headless") + ")");
        // The app's activity is shown (its task window is open), as the
        // window manager reports for a visible app token.
        int res = WindowManagerGlobal.ADD_OKAY;
        if (w != null) {
            res |= WindowManagerGlobal.ADD_FLAG_APP_VISIBLE;
        }
        if (WindowManagerService.TOUCH_MODE.in()) {
            res |= WindowManagerGlobal.ADD_FLAG_IN_TOUCH_MODE;
        }
        return res;
    }

    /**
     * The window's input channel: for the activity's window the task
     * window's InputChannel from sysd's compositor (ADR 0086), for another
     * window (a dialog, a popup) one of its own that the compositor routes
     * that window's input to (ADR 0108). Without a task window (it closed
     * while the app was starting) sysd gives one whose other end is closed,
     * as Android's is for a window that was removed. A channel pair made here
     * can only go to this process: a descriptor that another process gets has
     * to be a Windows handle.
     */
    private void inputChannel(State s, TaskWindows.Window w, WindowManager.LayoutParams attrs,
            InputChannel out) {
        String name = s.title != null ? String.valueOf(s.title) : "window";
        boolean main = attrs == null
                || attrs.type == WindowManager.LayoutParams.TYPE_BASE_APPLICATION;
        ProcessRun run = s.run;
        boolean ask = run != null
                && (w != null || Binder.getCallingPid() != android.os.Process.myPid());
        if (ask && !main) {
            long[] channel = mWindows.requestChildInput(run, INPUT_CHANNEL_WAIT_MS);
            if (channel != null) {
                try {
                    InputChannel ch = InputChannels.fromHandle(name, channel[1], null);
                    ch.copyTo(out);
                    // The app holds its copy; this one would keep the
                    // channel open after the app's window is gone, and the
                    // compositor sees a window go by its channel closing.
                    ch.dispose();
                    s.input = channel[0];
                    return;
                } catch (Throwable e) {
                    Slog.w(TAG, "cannot make an InputChannel of sysd's pipe", e);
                    mWindows.removeChildInput(run, channel[0]);
                }
            }
        } else if (ask) {
            long[] channel = mWindows.requestInputChannel(run, INPUT_CHANNEL_WAIT_MS);
            if (channel != null) {
                try {
                    InputChannel ch = InputChannels.fromHandle(name, channel[1], null);
                    ch.copyTo(out);
                    // The app holds its copy; this one would keep the
                    // channel open after the app's window is gone, and the
                    // compositor sees a window go by its channel closing.
                    ch.dispose();
                    if (attrs != null && attrs.token != null) {
                        s.activity = attrs.token;
                        s.main = channel[0];
                    }
                    return;
                } catch (Throwable e) {
                    // The InputChannel natives may not be built yet.
                    Slog.w(TAG, "cannot make an InputChannel of sysd's pipe", e);
                }
            }
        }
        try {
            InputChannel[] pair = InputChannel.openInputChannelPair(name);
            // The server end stays here; input is not delivered on it.
            pair[1].copyTo(out);
        } catch (Throwable e) {
            Slog.w(TAG, "no input channel for " + name, e);
        }
    }


    @Override
    public void onRectangleOnScreenRequested(IBinder token, Rect rectangle, int source) {
        // A view asked to bring a rectangle on screen (requestRectangleOnScreen).
        // Android passes it to accessibility services for magnification;
        // Andruna runs none (ADR 0139), so nobody acts on it.
    }

    @Override
    public void remove(IBinder clientToken) {
        State s;
        synchronized (mStates) {
            s = mStates.remove(clientToken);
        }
        if (s != null && s.child >= 0) {
            mWindows.removeSurface(s.run, s.child);
        }
        if (s != null && s.input >= 0) {
            mWindows.removeChildInput(s.run, s.input);
        }
        if (s != null && s.activity != null) {
            INPUT_FOCUS.hidden(s.run, s.activity, s.main);
        }
        if (s != null) {
            if (s.run != null) {
                KEYBOARD.hidden(s.run, clientToken);
                sSecure.remove(s.run.process().words(), clientToken);
            }
            releaseControl(s);
        }
        mWindows.releaseSurface(clientToken);
    }

    /**
     * The control naming compositor surface {@code id} for the window: the
     * one it got before while the surface is the same (resized to the new
     * buffer size), else a new one.
     */
    private static SurfaceControl controlFor(State s, long id, int format, int width,
            int height, String callsite) {
        synchronized (s) {
            if (s.control != null && s.controlSurface == id && s.control.isValid()) {
                if (s.controlWidth != width || s.controlHeight != height) {
                    new SurfaceControl.Transaction()
                            .setBufferSize(s.control, width, height).apply();
                    s.controlWidth = width;
                    s.controlHeight = height;
                }
                return s.control;
            }
            if (s.control != null) {
                s.control.release();
            }
            s.control = new SurfaceControl.Builder()
                    .setName(s.title != null ? String.valueOf(s.title) : s.packageName)
                    .setBufferSize(width, height)
                    .setFormat(format)
                    .setMetadata(METADATA_ANDRUNA_SURFACE_LOW, (int) id)
                    .setMetadata(METADATA_ANDRUNA_SURFACE_HIGH, (int) (id >>> 32))
                    .setCallsite(callsite)
                    .build();
            s.controlSurface = id;
            s.controlWidth = width;
            s.controlHeight = height;
            return s.control;
        }
    }

    private static void releaseControl(State s) {
        synchronized (s) {
            if (s.control != null) {
                s.control.release();
                s.control = null;
            }
            s.controlSurface = -1;
        }
    }

    @Override
    public int relayout(IWindow window, WindowManager.LayoutParams attrs, int requestedWidth,
            int requestedHeight, int viewVisibility, int flags, int seq, int lastSyncSeqId,
            WindowRelayoutResult outRelayoutResult, SurfaceControl outSurface) {
        State s;
        synchronized (mStates) {
            s = mStates.get(window.asBinder());
        }
        if (s != null && attrs != null) {
            s.title = attrs.getTitle();
            secureFlag(s, window.asBinder(), attrs);
        }
        TaskWindows.Window w = taskWindow(s);
        if (w != null) {
            mWindows.reportTo(w.run, this);
        }
        if (s != null && s.run != null && viewVisibility != View.VISIBLE) {
            KEYBOARD.hidden(s.run, window.asBinder());
        }
        TouchKeyboard.Cover cover = w != null ? KEYBOARD.cover(w.run) : null;
        fill(outRelayoutResult, w);
        if (s != null && s.activity != null) {
            // The app attached its views before it asks for this layout: it
            // can take the focus.
            if (viewVisibility == View.VISIBLE) {
                INPUT_FOCUS.shown(s.run, s.activity, s.main);
            } else {
                INPUT_FOCUS.hidden(s.run, s.activity, s.main);
            }
        }
        // The activity's window draws into the task window's main surface;
        // the others (dialogs, popups) get surfaces of their own in the
        // same task window (ADR 0108). By type, as the input channels are
        // given: a dialog shown in onCreate is laid out before the
        // activity's window and must not take its surface. Nor must an
        // activity above one that is shown on a surface of its own: the main
        // surface is below it (ActivityOrder).
        boolean base = s != null && s.isActivity();
        if (w != null && s != null && (s.child >= 0 || (viewVisibility == View.VISIBLE
                && (!base || (s.surface < 0 && !mayTakeMain(s))
                || !mWindows.claimSurface(w.run, window.asBinder()))))) {
            if (s.child < 0) {
                // One that had the main surface does not come back to it.
                mWindows.releaseSurface(window.asBinder());
            }
            int res = relayoutChild(s, w, attrs, requestedWidth, requestedHeight,
                    viewVisibility, outRelayoutResult, outSurface, true);
            if ((res & WindowManagerGlobal.RELAYOUT_RES_SURFACE_CHANGED) != 0) {
                catchUp(s, w, cover);
            }
            return res;
        }
        if (s != null && w != null) {
            s.frame = new Rect(w.left, w.top, w.left + w.width, w.top + w.height);
        }
        if (w == null || viewVisibility != View.VISIBLE || outSurface == null) {
            // Headless, or not shown: outSurface stays invalid.
            if (s != null) {
                s.surface = -1;
            }
            return 0;
        }
        int res = 0;
        int format = attrs != null ? attrs.format : android.graphics.PixelFormat.OPAQUE;
        SurfaceControl sc = controlFor(s, w.surface, format, w.width, w.height,
                "AndrunaWindowSession.relayout");
        outSurface.copyFrom(sc, "AndrunaWindowSession.relayout");
        if (s.surface != w.surface) {
            res |= WindowManagerGlobal.RELAYOUT_RES_SURFACE_CHANGED;
            if (s.surface < 0) {
                res |= WindowManagerGlobal.RELAYOUT_RES_FIRST_TIME;
            }
            s.surface = w.surface;
            catchUp(s, w, cover);
        }
        return res;
    }

    /**
     * The window has a surface since it was laid out in {@code w} with the
     * keyboard at {@code cover}: a change that came before it had one was
     * not reported to it.
     */
    private void catchUp(State s, TaskWindows.Window w, TouchKeyboard.Cover cover) {
        TaskWindows.Window now = mWindows.get(s.run);
        if (now == null || (TaskWindows.sameFrame(now, w)
                && KEYBOARD.cover(now.run).same(cover))) {
            return;
        }
        if (s.child >= 0) {
            resizedChild(s, now, false);
        } else {
            frameActivities(now);
            resizedMain(s.window.asBinder(), now);
        }
    }

    /**
     * Relayout of a window that is not the task window's main one (a
     * dialog, a popup): its frame as WindowManagerService computes it
     * (WindowLayout, inside the task window, a sub-window against its
     * parent's frame) and a surface of its own at that frame, above the
     * task's earlier windows. Without {@code create} a window that has no
     * surface (any more) stays without one: only the app's own layout asks
     * for one, since that waits for sysd and for the activities.
     */
    private int relayoutChild(State s, TaskWindows.Window w, WindowManager.LayoutParams attrs,
            int requestedWidth, int requestedHeight, int viewVisibility,
            WindowRelayoutResult out, SurfaceControl outSurface, boolean create) {
        // ViewRootImpl sends its attributes only when they changed (null
        // otherwise, as WindowManagerService's relayoutWindow takes them):
        // a relayout for a new size keeps the window's last ones. Taking
        // null for hidden removed a dialog's surface when the task window
        // became narrower than the dialog, leaving its WebView alone.
        if (attrs == null) {
            attrs = s.attrs;
        }
        if (viewVisibility != View.VISIBLE || outSurface == null || attrs == null) {
            synchronized (s) {
                if (s.child >= 0) {
                    mWindows.removeSurface(s.run, s.child);
                    s.child = -1;
                    s.childFrame = null;
                }
                // A hidden window takes no input, as Android's dispatcher skips
                // windows that are not visible, until it is shown and placed
                // again. A hidden dialog otherwise kept every touch.
                s.wantedFrame = null;
                placeInput(s);
                s.surface = -1;
            }
            return 0;
        }
        if (attrs != s.attrs) {
            s.attrs = new WindowManager.LayoutParams();
            s.attrs.copyFrom(attrs);
            s.untouchable = (attrs.flags & WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE) != 0;
            // As the input dispatcher: a window that cannot get the focus
            // is not modal either.
            s.modal = (attrs.flags & (WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                    | WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE)) == 0;
        }
        s.requestedWidth = requestedWidth;
        s.requestedHeight = requestedHeight;
        Rect task = new Rect(w.left, w.top, w.left + w.width, w.top + w.height);
        android.window.ClientWindowFrames frames = out != null ? out.frames
                : new android.window.ClientWindowFrames();
        frames.attachedFrame = null;
        if (attrs.type >= WindowManager.LayoutParams.FIRST_SUB_WINDOW
                && attrs.type <= WindowManager.LayoutParams.LAST_SUB_WINDOW) {
            State parent;
            synchronized (mStates) {
                parent = attrs.token != null ? mStates.get(attrs.token) : null;
            }
            frames.attachedFrame = parent != null && parent.frame != null
                    ? new Rect(parent.frame) : new Rect(task);
        }
        InsetsState insets = out != null ? out.insetsState : new InsetsState();
        synchronized (mLayout) {
            // The app's screen is its window (ADR 0279).
            mLayout.computeFrames(attrs, insets, task, task,
                    android.app.WindowConfiguration.WINDOWING_MODE_FREEFORM, requestedWidth,
                    requestedHeight, WindowInsets.Type.defaultVisible(), 1f, frames);
        }
        Rect frame = new Rect(frames.frame);
        if (frame.isEmpty()) {
            return 0;
        }
        s.frame = frame;
        Slog.i(TAG, "child window " + s.title + " requested " + requestedWidth + "x"
                + requestedHeight + " frame " + frame + " insets " + attrs.surfaceInsets);
        // The surface holds the window's surface insets around its frame
        // (a dialog's shadow): ViewRootImpl draws the content at their
        // offset, as SurfaceFlinger positions such a surface.
        Rect surface = new Rect(frame);
        if (attrs.surfaceInsets != null) {
            surface.left -= attrs.surfaceInsets.left;
            surface.top -= attrs.surfaceInsets.top;
            surface.right += attrs.surfaceInsets.right;
            surface.bottom += attrs.surfaceInsets.bottom;
        }
        Rect rel = new Rect(surface);
        rel.offset(-w.left, -w.top);
        if (create && s.child < 0) {
            // Not under the window's lock: a resize that comes meanwhile
            // takes it on the thread that brings sysd's answer.
            s.z = zFor(s);
            long child = mWindows.requestSurface(s.run, s.z,
                    android.graphics.PixelFormat.formatHasAlpha(attrs.format), rel,
                    SURFACE_WAIT_MS);
            synchronized (s) {
                if (child < 0) {
                    s.surface = -1;
                    return 0;
                }
                s.childFrame = rel;
                s.sizing = false;
                s.dim = -1;
                s.child = child;
            }
            if ((attrs.flags & (WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                    | WindowManager.LayoutParams.FLAG_ALT_FOCUSABLE_IM)) == 0) {
                KEYBOARD.focused(s.run, s.window.asBinder());
            }
        }
        synchronized (s) {
            return s.child < 0 ? 0 : placeChild(s, w, attrs, frame, surface, rel, outSurface);
        }
    }

    /**
     * Puts the surface and the input of a window that has a surface of its
     * own at {@code frame}: {@code surface} with its surface insets, and
     * {@code rel} that relative to the task window. Called with {@code s}
     * locked, so it is not hidden meanwhile.
     */
    private int placeChild(State s, TaskWindows.Window w, WindowManager.LayoutParams attrs,
            Rect frame, Rect surface, Rect rel, SurfaceControl outSurface) {
        int res = 0;
        if (!rel.equals(s.childFrame)) {
            s.sizing |= rel.width() != s.childFrame.width()
                    || rel.height() != s.childFrame.height();
            mWindows.layoutSurface(s.run, s.child, rel);
            s.childFrame = rel;
        }
        // FLAG_DIM_BEHIND: the window manager's dim layer below the window,
        // over the task, at its dimAmount (a dialog theme's
        // backgroundDimAmount).
        int dim = dimPerMille(attrs);
        if (dim != s.dim) {
            mWindows.dimSurface(s.run, s.child, dim);
            s.dim = dim;
        }
        SurfaceControl sc = controlFor(s, s.child, attrs.format, surface.width(),
                surface.height(), "AndrunaWindowSession.relayoutChild");
        outSurface.copyFrom(sc, "AndrunaWindowSession.relayoutChild");
        // A window that takes neither touches nor keys (a toast) lets them
        // through to the windows below: its channel is not placed.
        boolean takesInput = (attrs.flags & WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE) == 0
                || (attrs.flags & WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0;
        s.wantedFrame = null;
        if (takesInput) {
            // Its input: the window's frame (without the surface insets).
            Rect inputFrame = new Rect(frame);
            inputFrame.offset(-w.left, -w.top);
            int flags = 0;
            // Not a window that cannot get the focus (LayoutParams.isModal): a
            // field's cursor handle took every touch while it was shown.
            if (s.modal) {
                flags |= TaskWindows.CHILD_TOUCH_MODAL;
            }
            if ((attrs.flags & WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0) {
                flags |= TaskWindows.CHILD_FOCUSABLE;
            }
            if ((attrs.flags & WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH) != 0) {
                flags |= TaskWindows.CHILD_WATCH_OUTSIDE;
            }
            s.wantedFrame = inputFrame;
            s.wantedFlags = flags;
        }
        placeInput(s);
        if (s.surface != s.child) {
            res |= WindowManagerGlobal.RELAYOUT_RES_SURFACE_CHANGED;
            if (s.surface < 0) {
                res |= WindowManagerGlobal.RELAYOUT_RES_FIRST_TIME;
            }
            s.surface = s.child;
        }
        return res;
    }

    /**
     * Places the channel of a dialog or popup where its window is, or takes
     * it out of input: while another activity is above its own, which gets
     * the touches and the keys though the window may still be shown. Called
     * with {@code s} locked.
     */
    private static void placeInput(State s) {
        if (s.input < 0) {
            return;
        }
        Rect frame = s.ofActivity && INPUT_FOCUS.covered(s.run, s.owner) ? null : s.wantedFrame;
        if (frame == null) {
            if (s.inputFrame != null) {
                TaskWindows.INSTANCE.hideChildInput(s.run, s.input);
                s.inputFrame = null;
            }
        } else if (!frame.equals(s.inputFrame) || s.wantedFlags != s.inputFlags) {
            TaskWindows.INSTANCE.bindChildInput(s.run, s.input, s.child, frame, s.wantedFlags);
            s.inputFrame = frame;
            s.inputFlags = s.wantedFlags;
        }
    }

    /** The topmost activity in {@code run} may be another one ({@link #INPUT_FOCUS}). */
    static void placeInputs(ProcessRun run) {
        List<State> windows = new java.util.ArrayList<>();
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (run.equals(s.run) && s.input >= 0) {
                    windows.add(s);
                }
            }
        }
        for (State s : windows) {
            synchronized (s) {
                placeInput(s);
            }
        }
    }

    /**
     * The dim a window asks for below it, in thousandths: its
     * {@code dimAmount} when it has {@code FLAG_DIM_BEHIND}, else 0.
     */
    static int dimPerMille(WindowManager.LayoutParams attrs) {
        if ((attrs.flags & WindowManager.LayoutParams.FLAG_DIM_BEHIND) == 0
                || !(attrs.dimAmount > 0f)) {
            return 0;
        }
        return Math.round(Math.min(attrs.dimAmount, 1f) * 1000f);
    }

    /**
     * The client computed its frame itself from its configuration's bounds
     * (ViewRootImpl's local layout, when the frame's position or size did
     * not both change) and sends only its attributes: the frame is the
     * task window's, and the surface does not change.
     */
    @Override
    public void relayoutAsync(IWindow window, WindowManager.LayoutParams attrs,
            int requestedWidth, int requestedHeight, int viewVisibility, int flags, int seq,
            int lastSyncSeqId) {
        State s;
        synchronized (mStates) {
            s = mStates.get(window.asBinder());
        }
        if (s != null && attrs != null) {
            s.title = attrs.getTitle();
            secureFlag(s, window.asBinder(), attrs);
        }
        // The app moved or sized its dialog or popup, not both, and counts
        // on the frame it worked out itself. The activity's window has its
        // frame from the task window (resized).
        TaskWindows.Window w = taskWindow(s);
        if (w != null && s.child >= 0 && viewVisibility == View.VISIBLE) {
            layoutAgain(s, w, attrs, requestedWidth, requestedHeight);
        }
    }

    /**
     * A shown child window's layout without the app waiting for it; what it
     * was given, or null when it is hidden meanwhile.
     */
    private WindowRelayoutResult layoutAgain(State s, TaskWindows.Window w,
            WindowManager.LayoutParams attrs, int width, int height) {
        WindowRelayoutResult r = new WindowRelayoutResult(
                new android.window.ClientWindowFrames(),
                new android.util.MergedConfiguration(), new InsetsState(), null);
        fill(r, w);
        SurfaceControl unused = new SurfaceControl();
        try {
            relayoutChild(s, w, attrs, width, height, View.VISIBLE, r, unused, false);
        } finally {
            unused.release();
        }
        return s.child >= 0 ? r : null;
    }

    /**
     * The activities' windows fill the task window. They do not ask for a
     * layout after a resize (ViewRootImpl works it out: the corner stays),
     * and popups, drags and screen readers go by their frames.
     */
    private static void frameActivities(TaskWindows.Window w) {
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (w.run.equals(s.run) && s.frame != null && s.child < 0
                        && s.isActivity()) {
                    s.frame = new Rect(w.left, w.top, w.left + w.width, w.top + w.height);
                }
            }
        }
    }

    @Override
    public void resized(IBinder window, TaskWindows.Window w) {
        frameActivities(w);
        if (window != null) {
            resizedMain(window, w);
        }
        relayoutChildren(w);
    }

    /** The window that draws into the main surface has it in a new size. */
    private void resizedMain(IBinder window, TaskWindows.Window w) {
        WindowRelayoutResult r = new WindowRelayoutResult(new android.window.ClientWindowFrames(),
                new android.util.MergedConfiguration(), new InsetsState(), null);
        fill(r, w);
        try {
            // Oneway: ViewRootImpl schedules a traversal, relayouts with the
            // new frame and reports the drawn frame (reportDraw).
            IWindow.Stub.asInterface(window).resized(r, true /* reportDraw */,
                    false /* forceLayout */, android.view.Display.DEFAULT_DISPLAY,
                    false /* syncWithBuffers */, false /* dragResizing */);
            Slog.i(TAG, "resized " + w);
        } catch (RemoteException e) {
            Slog.w(TAG, "resize not delivered to " + w.run, e);
        }
    }

    /**
     * The task window's frame changed: its other shown windows (dialogs,
     * popups) are laid out again in it, as WindowManagerService lays out
     * every window of a resized task. Each gets its new frame (a centered
     * dialog stays centered, a full-screen one fills the new size), its
     * surface and input placed there, and {@code IWindow.resized} with the
     * frame and the new configuration.
     */
    private void relayoutChildren(TaskWindows.Window w) {
        java.util.List<State> children = new java.util.ArrayList<>();
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (w.run.equals(s.run) && s.child >= 0 && s.attrs != null
                        && s.window != null) {
                    children.add(s);
                }
            }
        }
        // Parents first: a sub-window is laid out against its parent's frame.
        children.sort(java.util.Comparator.comparingInt(s -> s.z));
        for (State s : children) {
            resizedChild(s, w, false);
        }
    }

    /**
     * The app draws once for a new size, which can be before its surface has
     * it: it draws again, or what is still (a dialog, a page) stays in the
     * old size.
     */
    @Override
    public void laidOut(TaskWindows.Window w, long id, int width, int height) {
        State of = null;
        synchronized (mStates) {
            for (State s : mStates.values()) {
                if (w.run.equals(s.run) && s.child == id) {
                    of = s;
                }
            }
        }
        if (of == null) {
            return;
        }
        synchronized (of) {
            // Else a later size is on its way.
            if (!of.sizing || of.childFrame == null || of.childFrame.width() != width
                    || of.childFrame.height() != height) {
                return;
            }
            of.sizing = false;
        }
        resizedChild(of, w, true);
    }

    /** {@code force}: it lays out and draws though its frame is the same. */
    private void resizedChild(State s, TaskWindows.Window w, boolean force) {
        try {
            WindowRelayoutResult r = layoutAgain(s, w, s.attrs, s.requestedWidth,
                    s.requestedHeight);
            if (r == null) {
                return;
            }
            s.window.resized(r, true /* reportDraw */, force,
                    android.view.Display.DEFAULT_DISPLAY, false /* syncWithBuffers */,
                    false /* dragResizing */);
            Slog.i(TAG, "resized child window " + s.title + " frame " + s.frame);
        } catch (RemoteException | RuntimeException e) {
            Slog.w(TAG, "child window " + s.title + " not resized", e);
        }
    }

    @Override
    public void finishDrawing(IWindow window, SurfaceControl.Transaction postDrawTransaction,
            int seqId) {
        State s;
        synchronized (mStates) {
            s = mStates.get(window.asBinder());
        }
        if (postDrawTransaction != null) {
            // The compositor shows the surface's frames as they are
            // presented; nothing in the transaction applies to it.
            postDrawTransaction.close();
        }
        if (s != null && s.surface >= 0 && !s.drawnReported) {
            s.drawnReported = true;
            if (s.run != null) {
                Control.reply("drawn " + s.run.process().words());
            }
        }
    }

    @Override
    public void setOnBackInvokedCallbackInfo(IWindow window,
            OnBackInvokedCallbackInfo callbackInfo) {
    }
}
