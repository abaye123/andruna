package org.andruna.server;

import android.content.pm.UserInfo;
import android.os.Binder;
import android.os.Bundle;
import android.os.IUserManager;
import android.os.Parcel;
import android.os.RemoteException;

import org.andruna.server.gen.UnsupportedIUserManager;

/**
 * {@code user}: Andruna has one Android user, user 0, the main, primary,
 * administrator user (the Windows user who runs Andruna). It is running and
 * unlocked while Andruna runs (Windows has unlocked the session).
 *
 * <p>Implemented: getUserInfo, getProfileIds, getUserSerialNumber, getUserHandle,
 * isUserRunning, isUserUnlocked, isUserUnlockingOrUnlocked,
 * isUserForeground, isAdminUser; no organization manages the device and no user
 * is restricted ({@link RestrictionsService}), so
 * getUserRestrictions, getApplicationRestrictions and
 * getApplicationRestrictionsForUser are empty, never null. Other methods:
 * Android's unsupported path.
 */
public final class UserManagerService extends UnsupportedIUserManager {
    public static final String NAME = "user";
    private final Control mControl;
    private final Coverage mCoverage;

    public UserManagerService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), IUserManager.Stub.class);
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
    public UserInfo getUserInfo(int userId) {
        if (userId != Packages.USER) {
            return null;
        }
        UserInfo u = new UserInfo(Packages.USER, null, UserInfo.FLAG_PRIMARY
                | UserInfo.FLAG_ADMIN | UserInfo.FLAG_FULL | UserInfo.FLAG_SYSTEM
                | UserInfo.FLAG_MAIN);
        u.serialNumber = 0;
        return u;
    }

    @Override
    public int[] getProfileIds(int userId, boolean enabledOnly) {
        return userId == Packages.USER ? new int[] {Packages.USER} : new int[0];
    }

    @Override
    public int getUserSerialNumber(int userId) {
        return userId == Packages.USER ? 0 : -1;
    }

    /** The user with a serial number, as getUserSerialNumber gives it; USER_NULL for none. */
    @Override
    public int getUserHandle(int userSerialNumber) {
        return userSerialNumber == 0 ? Packages.USER : android.os.UserHandle.USER_NULL;
    }

    @Override
    public boolean isUserRunning(int userId) {
        return userId == Packages.USER;
    }

    @Override
    public boolean isUserUnlocked(int userId) {
        return userId == Packages.USER;
    }

    @Override
    public boolean isUserUnlockingOrUnlocked(int userId) {
        return userId == Packages.USER;
    }

    @Override
    public Bundle getUserRestrictions(int userId) {
        return new Bundle();
    }

    @Override
    public Bundle getApplicationRestrictions(String packageName) {
        return getApplicationRestrictionsForUser(packageName, Packages.USER);
    }

    /** An app asks about itself only. */
    @Override
    public Bundle getApplicationRestrictionsForUser(String packageName, int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), packageName);
        return new Bundle();
    }

    @Override
    public boolean isUserForeground(int userId) {
        return userId == Packages.USER;
    }

    @Override
    public boolean isAdminUser(int userId) {
        return userId == Packages.USER;
    }
}
