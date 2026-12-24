package org.andruna.server;

import android.hardware.input.IInputDevicesChangedListener;
import android.hardware.input.IInputManager;
import android.os.Parcel;
import android.os.RemoteException;
import android.view.InputDevice;

import org.andruna.server.gen.UnsupportedIInputManager;

/**
 * {@code input} on a system where andruna_inputd is not running (ADR 0054,
 * ADR 0154). Android always has this service; without it
 * {@code InputManagerGlobal.getInstance()} is null and every
 * {@code VelocityTracker.obtain()} (scrolling views, switches) throws.
 * andruna_inputd registers {@code input} before the system server starts
 * when sysd runs it, and then this one is not registered.
 *
 * <p>Implemented as Android answers with no input devices known:
 * getVelocityTrackerStrategy (null: the property is unset, so the default
 * strategy), getInputDeviceIds (none), getInputDevice (null),
 * hasKeys (none), registerInputDevicesChangedListener (kept; no device ever
 * changes).
 * Other methods: Android's unsupported path.
 */
public final class InputManagerService extends UnsupportedIInputManager {
    public static final String NAME = "input";
    private final Coverage mCoverage;

    public InputManagerService() {
        super(Permissions.Enforcer.INSTANCE);
        mCoverage = new Coverage(NAME, getClass(), IInputManager.Stub.class);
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
    public String getVelocityTrackerStrategy() {
        return null;
    }

    @Override
    public int[] getInputDeviceIds() {
        return new int[0];
    }

    @Override
    public InputDevice getInputDevice(int deviceId) {
        return null;
    }

    /** No device has a key; Android answers with the caller's array all false. */
    @Override
    public boolean hasKeys(int deviceId, int sourceMask, int[] keyCodes, boolean[] keyExists) {
        return false;
    }

    @Override
    public void registerInputDevicesChangedListener(IInputDevicesChangedListener listener) {
        // No devices are known, so none ever changes.
    }
}
