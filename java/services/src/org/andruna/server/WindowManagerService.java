package org.andruna.server;

import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteException;
import android.view.IWindowManager;
import android.view.IWindowSession;
import android.view.IWindowSessionCallback;

import org.andruna.server.gen.UnsupportedIWindowManager;

/**
 * {@code window}: window sessions for app processes ({@link WindowSession}).
 * A window of a package with a task window draws into the compositor
 * surface sysd handed to its process (ADR 0085); other windows are
 * headless.
 *
 * <p>Implemented: openSession, getCurrentAnimatorScale (1, the default of
 * the animator duration scale setting), hasNavigationBar (false: a PC has
 * no navigation bar), isKeyguardSecure (KeyguardManager.isKeyguardSecure:
 * whether Windows Hello can verify the user, as isDeviceSecure, ADR 0169),
 * setInTouchMode and isInTouchMode (one state for every window).
 * Other methods: Android's unsupported path.
 */
public final class WindowManagerService extends UnsupportedIWindowManager {
    public static final String NAME = "window";
    static final TouchMode TOUCH_MODE = new TouchMode(Control::reply);

    private final Control.DisplaySpec mDisplay;
    private final Control mControl;
    private final WindowsHello mHello;
    private final DragDrop mDrags;
    private final Coverage mCoverage;

    public WindowManagerService(Control.DisplaySpec display, Control control,
            WindowsHello hello, DragDrop drags) {
        super(Permissions.Enforcer.INSTANCE);
        mDisplay = display;
        mControl = control;
        mHello = hello;
        mDrags = drags;
        mCoverage = new Coverage(NAME, getClass(), IWindowManager.Stub.class);
        control.addTaskListener(new Control.TaskListener() {
            @Override
            public void onTaskDisplay(ProcessRun run, Control.DisplaySpec d) {}

            @Override
            public void onTaskConfig(ProcessRun run, TaskConfig config) {}

            @Override
            public void onWindowState(ProcessRun run, Lifecycle.Window state) {
                TOUCH_MODE.focus(run, state == Lifecycle.Window.FOCUSED);
            }

            @Override
            public void onWindowInput(ProcessRun run) {
                TOUCH_MODE.used(run);
            }
        });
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

    @Override
    public IWindowSession openSession(IWindowSessionCallback callback) {
        return new WindowSession(mDisplay, mControl, TaskWindows.INSTANCE, mDrags);
    }

    @Override
    public float getCurrentAnimatorScale() {
        return 1.0f;
    }

    @Override
    public boolean hasNavigationBar(int displayId) {
        return false;
    }

    /**
     * A window left touch mode or went back to it ({@link TouchMode}): Android
     * asks for the focused window's process, or MODIFY_TOUCH_MODE_STATE, which
     * no app has.
     */
    @Override
    public void setInTouchMode(boolean inTouch, int displayId) {
        TaskWindows.Window w = TaskWindows.INSTANCE.of(Binder.getCallingPid());
        if (w != null) {
            TOUCH_MODE.set(w.run.key, inTouch);
        }
    }

    @Override
    public boolean isInTouchMode(int displayId) {
        return TOUCH_MODE.in();
    }

    @Override
    public boolean isKeyguardSecure(int userId) {
        return mHello.secure();
    }
}
