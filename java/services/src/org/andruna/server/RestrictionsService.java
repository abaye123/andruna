package org.andruna.server;

import android.content.Intent;
import android.content.IRestrictionsManager;
import android.os.Binder;
import android.os.Bundle;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.RemoteException;

import org.andruna.server.gen.UnsupportedIRestrictionsManager;

import java.util.ArrayList;
import java.util.List;

/**
 * {@code restrictions}: a device that no organization manages. There is no
 * device or profile owner that could set application restrictions, so they
 * are empty (never null, as on Android), and no restrictions provider to
 * ask for an approval, so asking throws what RestrictionsManagerService
 * throws without one.
 *
 * <p>Apps get the manager with {@code getSystemService} and use it without
 * a null check, since every Android device has it.
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class RestrictionsService extends UnsupportedIRestrictionsManager {
    public static final String NAME = "restrictions";

    private final Control mControl;
    private final Coverage mCoverage;

    public RestrictionsService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), IRestrictionsManager.Stub.class);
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

    /** An app asks about itself only. */
    private void enforceOwn(String packageName) {
        int uid = Binder.getCallingUid();
        if (uid == android.os.Process.SYSTEM_UID || uid == android.os.Process.myUid()) {
            return;
        }
        for (Control.Pkg p : mControl.packagesForUid(uid)) {
            if (p.name.equals(packageName)) {
                return;
            }
        }
        throw new SecurityException("uid " + uid + " is not " + packageName);
    }

    @Override
    public Bundle getApplicationRestrictions(String packageName) {
        enforceOwn(packageName);
        return new Bundle();
    }

    @Override
    public List<Bundle> getApplicationRestrictionsPerAdminForUser(int userId,
            String packageName) {
        enforceOwn(packageName);
        return new ArrayList<>();
    }

    @Override
    public boolean hasRestrictionsProvider() {
        return false;
    }

    @Override
    public void requestPermission(String packageName, String requestType, String requestId,
            PersistableBundle requestData) {
        throw noProvider();
    }

    @Override
    public Intent createLocalApprovalIntent() {
        throw noProvider();
    }

    private static IllegalStateException noProvider() {
        return new IllegalStateException(
                "Cannot request permission without a restrictions provider registered");
    }
}
