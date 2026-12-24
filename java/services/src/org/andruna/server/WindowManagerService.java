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
    /** Touch mode; true at the start: Android's config_defaultInTouchMode. */
    private static volatile boolean sInTouchMode = true;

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

    /** Whether new windows start in touch mode. */
    static boolean inTouchMode() {
        return sInTouchMode;
    }

    /**
     * A window left touch mode (Tab, an arrow key) or went back to it (a
     * touch, a click). One state for every display, as Android has it
     * without config_perDisplayFocusEnabled. Android takes it from the
     * process of the focused window; here from any that has a task window,
     * since the background driver uses windows without the focus. The open
     * windows are not told: each changes with its own next input.
     */
    @Override
    public void setInTouchMode(boolean inTouch, int displayId) {
        if (TaskWindows.INSTANCE.of(Binder.getCallingPid()) != null) {
            sInTouchMode = inTouch;
        }
    }

    @Override
    public boolean isInTouchMode(int displayId) {
        return sInTouchMode;
    }

    @Override
    public boolean isKeyguardSecure(int userId) {
        return mHello.secure();
    }
}
