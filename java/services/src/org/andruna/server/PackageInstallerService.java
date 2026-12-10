package org.andruna.server;

import android.content.pm.IPackageInstaller;
import android.content.pm.IPackageInstallerCallback;
import android.content.pm.IPackageInstallerSession;
import android.content.pm.PackageInstaller;
import android.content.pm.ParceledListSlice;
import android.os.Binder;
import android.os.Parcel;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIPackageInstaller;

/**
 * The installer behind {@code PackageManager.getPackageInstaller()}, which
 * is never null on Android. Packages are installed by Andruna itself, from
 * a file the user chose, so there are no install sessions: every list is
 * empty, callbacks are kept and have nothing to report, and an app that
 * asks to create a session gets the {@code SecurityException} documented
 * for "when installation services are unavailable", with Android's message
 * for a user who may not install apps. Other methods: Android's unsupported
 * path.
 */
public final class PackageInstallerService extends UnsupportedIPackageInstaller {
    private static final String TAG = "AndrunaPackageInstaller";

    private final Coverage mCoverage;
    private final RemoteCallbackList<IPackageInstallerCallback> mCallbacks =
            new RemoteCallbackList<>();

    public PackageInstallerService() {
        super(Permissions.Enforcer.INSTANCE);
        mCoverage = new Coverage("package_installer", getClass(), IPackageInstaller.Stub.class);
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
    public int createSession(PackageInstaller.SessionParams params, String installerPackageName,
            String installerAttributionTag, int userId) {
        int uid = Binder.getCallingUid();
        Missing.count(uid, "package_installer.createSession");
        Slog.w(TAG, "createSession from " + installerPackageName + " (uid " + uid
                + "): apps cannot install packages");
        throw new SecurityException("User restriction prevents installing");
    }

    @Override
    public IPackageInstallerSession openSession(int sessionId) {
        throw noAccess(sessionId);
    }

    @Override
    public void abandonSession(int sessionId) {
        throw noAccess(sessionId);
    }

    /** What Android says about a session that does not exist or is another app's. */
    private static SecurityException noAccess(int sessionId) {
        return new SecurityException("Caller has no access to session " + sessionId);
    }

    @Override
    public PackageInstaller.SessionInfo getSessionInfo(int sessionId) {
        return null;
    }

    @Override
    public ParceledListSlice getAllSessions(int userId) {
        return ParceledListSlice.emptyList();
    }

    @Override
    public ParceledListSlice getMySessions(String installerPackageName, int userId) {
        return ParceledListSlice.emptyList();
    }

    @Override
    public ParceledListSlice getStagedSessions() {
        return ParceledListSlice.emptyList();
    }

    @Override
    public void registerCallback(IPackageInstallerCallback callback, int userId) {
        mCallbacks.register(callback);
    }

    @Override
    public void unregisterCallback(IPackageInstallerCallback callback) {
        mCallbacks.unregister(callback);
    }
}
