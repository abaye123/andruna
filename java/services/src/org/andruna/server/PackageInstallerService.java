package org.andruna.server;

import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.IPackageInstaller;
import android.content.pm.IPackageInstallerCallback;
import android.content.pm.IPackageInstallerSession;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.content.pm.ParceledListSlice;
import android.content.pm.VersionedPackage;
import android.os.Binder;
import android.os.FileBridge;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.util.Slog;

import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.andruna.server.gen.UnsupportedIPackageInstaller;
import org.andruna.server.gen.UnsupportedIPackageInstallerSession;

/**
 * The installer behind {@code PackageManager.getPackageInstaller()}
 * (ADR 0211). An app's session is kept here; its files are staged by sysd
 * ({@code INSTALL_WRITE}), written by the app through a {@link FileBridge}
 * as on Android. A commit answers {@code STATUS_PENDING_USER_ACTION} with
 * the intent that confirms it; when the app starts that intent,
 * {@link InstallRequests} asks sysd to install ({@code INSTALL_COMMIT}),
 * which shows the confirmation, and the status receiver gets the final
 * status. {@code uninstall} answers {@code STATUS_PENDING_USER_ACTION} with
 * an uninstall intent the same way.
 *
 * <p>Not supported, with Android's exceptions: multi-package and staged
 * sessions ({@code IllegalArgumentException} at createSession), transfer.
 * Sessions are not kept across a restart of the system server; sysd
 * deletes their files when it starts.
 */
public final class PackageInstallerService extends UnsupportedIPackageInstaller {
    private static final String TAG = "AndrunaPackageInstaller";

    private final Coverage mCoverage;
    private final RemoteCallbackList<IPackageInstallerCallback> mCallbacks =
            new RemoteCallbackList<>();
    private volatile Control mControl;
    private volatile InstallRequests mRequests;
    private final Map<Integer, Session> mSessions = new HashMap<>();

    public PackageInstallerService() {
        super(Permissions.Enforcer.INSTANCE);
        mCoverage = new Coverage("package_installer", getClass(), IPackageInstaller.Stub.class);
    }

    /** Serves sessions from now on: who runs as which uid, and the requests. */
    void start(Control control, InstallRequests requests) {
        mControl = control;
        mRequests = requests;
        requests.setInstaller(this);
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

    /** One app's install session. */
    final class Session extends UnsupportedIPackageInstallerSession {
        final int id;
        final BrokerCodec.Caller caller;
        final PackageInstaller.SessionParams params;
        final long created = System.currentTimeMillis();
        final Set<String> names = new LinkedHashSet<>();
        final List<FileBridge> bridges = new ArrayList<>();
        float progress;
        IntentSender receiver;
        boolean committed;
        boolean finished;

        Session(int id, BrokerCodec.Caller caller, PackageInstaller.SessionParams params) {
            super(Permissions.Enforcer.INSTANCE);
            this.id = id;
            this.caller = caller;
            this.params = params;
        }

        private void checkOwner() {
            if (Binder.getCallingUid() != caller.uid
                    && Binder.getCallingUid() >= android.os.Process.FIRST_APPLICATION_UID) {
                throw new SecurityException("Caller has no access to session " + id);
            }
        }

        private synchronized void checkOpen() {
            if (committed || finished) {
                throw new SecurityException("Session " + id + " has been "
                        + (finished ? "finished" : "committed"));
            }
        }

        @Override
        public void setClientProgress(float p) {
            checkOwner();
            synchronized (this) {
                progress = p;
            }
        }

        @Override
        public void addClientProgress(float p) {
            checkOwner();
            synchronized (this) {
                progress += p;
            }
        }

        @Override
        public String[] getNames() {
            checkOwner();
            synchronized (this) {
                return names.toArray(new String[0]);
            }
        }

        @Override
        public ParcelFileDescriptor openWrite(String name, long offsetBytes, long lengthBytes) {
            checkOwner();
            checkOpen();
            if (offsetBytes != 0) {
                // sysd creates or empties the file; writing on from an offset
                // (resuming a download) would need the file kept.
                Missing.count(caller.uid, "package_installer.openWrite.offset");
                throw new IllegalArgumentException("Writing from offset " + offsetBytes
                        + " is not supported");
            }
            ParcelFileDescriptor target = stage(name);
            // The app's PackageInstaller.Session writes through a bridge (a
            // socket), as Android's installer hands it out.
            FileBridge bridge = new FileBridge();
            bridge.setTargetFile(target);
            bridge.start();
            synchronized (this) {
                bridges.add(bridge);
            }
            return bridge.getClientSocket();
        }

        @Override
        public void write(String name, long offsetBytes, long lengthBytes,
                ParcelFileDescriptor fd) {
            checkOwner();
            checkOpen();
            if (offsetBytes != 0) {
                throw new IllegalArgumentException("Writing from offset " + offsetBytes
                        + " is not supported");
            }
            try (ParcelFileDescriptor target = stage(name);
                    InputStream in = new FileInputStream(fd.getFileDescriptor());
                    OutputStream out = new FileOutputStream(target.getFileDescriptor())) {
                if (lengthBytes >= 0) {
                    in.transferTo(new LimitedOutput(out, lengthBytes));
                } else {
                    in.transferTo(out);
                }
            } catch (IOException e) {
                throw new IllegalStateException("Failed to write " + name + ": " + e.getMessage());
            }
        }

        private ParcelFileDescriptor stage(String name) {
            try {
                ParcelFileDescriptor pfd = InstallRequests.write(caller, id, name);
                synchronized (this) {
                    names.add(name);
                }
                return pfd;
            } catch (IOException e) {
                throw new IllegalStateException("Failed to write " + name + ": "
                        + e.getMessage());
            }
        }

        @Override
        public void close() {
            checkOwner();
        }

        @Override
        public void abandon() {
            checkOwner();
            PackageInstallerService.this.abandon(this);
        }

        @Override
        public void commit(IntentSender statusReceiver, boolean forTransfer) {
            checkOwner();
            if (forTransfer) {
                throw new IllegalArgumentException("Transferring sessions is not supported");
            }
            synchronized (this) {
                if (finished) {
                    throw new SecurityException("Session " + id + " has been finished");
                }
                if (committed) {
                    // Android ignores a second commit.
                    return;
                }
                committed = true;
                receiver = statusReceiver;
            }
            for (FileBridge b : bridgesOf(this)) {
                if (!b.isClosed()) {
                    b.forceClose();
                }
            }
            Intent confirm = new Intent(InstallRules.ACTION_CONFIRM_INSTALL)
                    .setPackage(InstallRules.PACKAGE)
                    .putExtra(PackageInstaller.EXTRA_SESSION_ID, id);
            Slog.i(TAG, "session " + id + " of " + caller.packageName
                    + " committed: waits for the user");
            InstallRequests.sendPending(statusReceiver, caller.uid, id, params.appPackageName,
                    confirm);
        }

        @Override
        public boolean isMultiPackage() {
            return false;
        }

        @Override
        public int[] getChildSessionIds() {
            return new int[0];
        }

        @Override
        public int getParentSessionId() {
            return PackageInstaller.SessionInfo.INVALID_ID;
        }

        @Override
        public boolean isStaged() {
            return false;
        }

        @Override
        public int getInstallFlags() {
            return params.installFlags;
        }

        @Override
        public void seal() {
            checkOwner();
        }

        @Override
        public boolean isApplicationEnabledSettingPersistent() {
            return params.applicationEnabledSettingPersistent;
        }

        @Override
        public boolean isRequestUpdateOwnership() {
            return (params.installFlags & PackageManager.INSTALL_REQUEST_UPDATE_OWNERSHIP) != 0;
        }

        synchronized PackageInstaller.SessionInfo info() {
            PackageInstaller.SessionInfo i = new PackageInstaller.SessionInfo();
            i.sessionId = id;
            i.userId = Packages.USER;
            i.installerPackageName = caller.packageName;
            i.installerUid = caller.uid;
            i.progress = progress;
            i.sealed = committed;
            i.active = committed && !finished;
            i.isCommitted = committed;
            i.mode = params.mode;
            i.installReason = params.installReason;
            i.installScenario = params.installScenario;
            i.sizeBytes = params.sizeBytes;
            i.appPackageName = params.appPackageName;
            i.appIcon = params.appIcon;
            i.appLabel = params.appLabel;
            i.installLocation = params.installLocation;
            i.originatingUri = params.originatingUri;
            i.originatingUid = params.originatingUid;
            i.referrerUri = params.referrerUri;
            i.installFlags = params.installFlags;
            i.parentSessionId = PackageInstaller.SessionInfo.INVALID_ID;
            i.childSessionIds = new int[0];
            i.createdMillis = created;
            i.updatedMillis = created;
            i.requireUserAction = params.requireUserAction;
            i.packageSource = params.packageSource;
            i.pendingUserActionReason = PackageInstaller.REASON_CONFIRM_PACKAGE_CHANGE;
            return i;
        }
    }

    private synchronized List<FileBridge> bridgesOf(Session s) {
        synchronized (s) {
            return new ArrayList<>(s.bridges);
        }
    }

    /** Counts what is written past the limit as an error, as Android's bridge does. */
    private static final class LimitedOutput extends OutputStream {
        private final OutputStream mOut;
        private long mLeft;

        LimitedOutput(OutputStream out, long limit) {
            mOut = out;
            mLeft = limit;
        }

        @Override
        public void write(int b) throws IOException {
            write(new byte[] {(byte) b}, 0, 1);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (len > mLeft) {
                throw new IOException("more than the length given");
            }
            mOut.write(b, off, len);
            mLeft -= len;
        }
    }

    // --- the installer ---------------------------------------------------------------

    private BrokerCodec.Caller caller(String packageName) {
        Control c = mControl;
        if (c == null) {
            throw new SecurityException("User restriction prevents installing");
        }
        return Broker.caller(c, packageName);
    }

    @Override
    public int createSession(PackageInstaller.SessionParams params, String installerPackageName,
            String installerAttributionTag, int userId) {
        BrokerCodec.Caller caller = caller(installerPackageName);
        InstallRequests requests = mRequests;
        if (requests == null) {
            throw new SecurityException("User restriction prevents installing");
        }
        if (params.isMultiPackage || params.isStaged) {
            Missing.count(caller.uid, "package_installer.createSession.multiPackageOrStaged");
            throw new IllegalArgumentException(
                    "Multi-package and staged sessions are not supported");
        }
        if (params.mode != PackageInstaller.SessionParams.MODE_FULL_INSTALL
                && params.mode != PackageInstaller.SessionParams.MODE_INHERIT_EXISTING) {
            throw new IllegalArgumentException("Invalid install mode: " + params.mode);
        }
        Session s;
        synchronized (this) {
            int open = 0;
            for (Session o : mSessions.values()) {
                if (o.caller.uid == caller.uid) {
                    open++;
                }
            }
            if (open >= InstallRequests.MAX_SESSIONS) {
                throw new IllegalStateException("Too many active sessions for UID "
                        + caller.uid);
            }
            int id;
            do {
                id = requests.newId();
            } while (mSessions.containsKey(id));
            s = new Session(id, caller, params);
            mSessions.put(id, s);
        }
        Slog.i(TAG, "session " + s.id + " created by " + caller.packageName
                + (params.appPackageName != null ? " for " + params.appPackageName : ""));
        broadcast(cb -> cb.onSessionCreated(s.id), caller.uid);
        return s.id;
    }

    private synchronized Session own(int sessionId) {
        Session s = mSessions.get(sessionId);
        int uid = Binder.getCallingUid();
        if (s == null || (s.caller.uid != uid && uid >= android.os.Process.FIRST_APPLICATION_UID)) {
            throw new SecurityException("Caller has no access to session " + sessionId);
        }
        return s;
    }

    @Override
    public IPackageInstallerSession openSession(int sessionId) {
        Session s = own(sessionId);
        s.checkOpen();
        return s;
    }

    @Override
    public void abandonSession(int sessionId) {
        abandon(own(sessionId));
    }

    @Override
    public void updateSessionAppLabel(int sessionId, String appLabel) {
        Session s = own(sessionId);
        synchronized (s) {
            s.params.appLabel = appLabel;
        }
    }

    @Override
    public void updateSessionAppIcon(int sessionId, android.graphics.Bitmap appIcon) {
        Session s = own(sessionId);
        synchronized (s) {
            s.params.appIcon = appIcon;
        }
    }

    private void abandon(Session s) {
        synchronized (this) {
            if (mSessions.remove(s.id) == null) {
                return;
            }
        }
        synchronized (s) {
            s.finished = true;
        }
        for (FileBridge b : bridgesOf(s)) {
            b.forceClose();
        }
        long ident = Binder.clearCallingIdentity();
        try {
            InstallRequests.abandonQuietly(s.caller, s.id);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        Slog.i(TAG, "session " + s.id + " of " + s.caller.packageName + " abandoned");
        broadcast(cb -> cb.onSessionFinished(s.id, false), s.caller.uid);
    }

    /** The committed session {@code id} of {@code uid} that waits for the user, or null. */
    synchronized Session confirming(int id, int uid) {
        Session s = mSessions.get(id);
        if (s == null || s.caller.uid != uid) {
            return null;
        }
        synchronized (s) {
            return s.committed && !s.finished ? s : null;
        }
    }

    /** sysd answered the commit of {@code s}: the app's receiver gets the status. */
    void finished(Session s, InstallRequests.Outcome o) {
        synchronized (this) {
            mSessions.remove(s.id);
        }
        synchronized (s) {
            s.finished = true;
        }
        InstallRequests.sendStatus(s.receiver, s.caller.uid, s.id, o, false);
        broadcast(cb -> cb.onSessionFinished(s.id, o.legacy == PackageManager.INSTALL_SUCCEEDED),
                s.caller.uid);
    }

    /** A package was removed: its sessions go too. */
    Map<String, Integer> forgetPackage(String packageName) {
        List<Session> gone = new ArrayList<>();
        synchronized (this) {
            for (Session s : mSessions.values()) {
                if (s.caller.packageName.equals(packageName)) {
                    gone.add(s);
                }
            }
        }
        for (Session s : gone) {
            abandon(s);
        }
        return Map.of("install-sessions", gone.size());
    }

    @Override
    public PackageInstaller.SessionInfo getSessionInfo(int sessionId) {
        Session s;
        synchronized (this) {
            s = mSessions.get(sessionId);
        }
        int uid = Binder.getCallingUid();
        // Android shows a session to its installer (and to the system).
        return s != null && (s.caller.uid == uid || uid < android.os.Process.FIRST_APPLICATION_UID)
                ? s.info() : null;
    }

    @Override
    public ParceledListSlice getAllSessions(int userId) {
        return new ParceledListSlice<>(sessionsOf(Binder.getCallingUid()));
    }

    @Override
    public ParceledListSlice getMySessions(String installerPackageName, int userId) {
        BrokerCodec.Caller caller = caller(installerPackageName);
        return new ParceledListSlice<>(sessionsOf(caller.uid));
    }

    private List<PackageInstaller.SessionInfo> sessionsOf(int uid) {
        List<Session> all;
        synchronized (this) {
            all = new ArrayList<>(mSessions.values());
        }
        List<PackageInstaller.SessionInfo> out = new ArrayList<>();
        for (Session s : all) {
            if (s.caller.uid == uid || uid < android.os.Process.FIRST_APPLICATION_UID) {
                out.add(s.info());
            }
        }
        return out;
    }

    @Override
    public ParceledListSlice getStagedSessions() {
        return ParceledListSlice.emptyList();
    }

    @Override
    public void registerCallback(IPackageInstallerCallback callback, int userId) {
        mCallbacks.register(callback, Binder.getCallingUid());
    }

    @Override
    public void unregisterCallback(IPackageInstallerCallback callback) {
        mCallbacks.unregister(callback);
    }

    private interface Call {
        void on(IPackageInstallerCallback cb) throws RemoteException;
    }

    /** Tells the callbacks of {@code uid} (a session is its installer's). */
    private void broadcast(Call call, int uid) {
        synchronized (mCallbacks) {
            int n = mCallbacks.beginBroadcast();
            try {
                for (int i = 0; i < n; i++) {
                    Object cookie = mCallbacks.getBroadcastCookie(i);
                    if (!(cookie instanceof Integer u) || u != uid) {
                        continue;
                    }
                    try {
                        call.on(mCallbacks.getBroadcastItem(i));
                    } catch (RemoteException e) {
                        // Gone: the list drops it.
                    }
                }
            } finally {
                mCallbacks.finishBroadcast();
            }
        }
    }

    /**
     * {@code PackageInstaller.uninstall}: an app that requests
     * {@code REQUEST_DELETE_PACKAGES} gets {@code STATUS_PENDING_USER_ACTION}
     * with the intent that asks the user, as on Android.
     */
    @Override
    public void uninstall(VersionedPackage versionedPackage, String callerPackageName, int flags,
            IntentSender statusReceiver, int userId) {
        BrokerCodec.Caller caller = caller(callerPackageName);
        InstallRequests requests = mRequests;
        String target = versionedPackage.getPackageName();
        if (requests == null || Permissions.check(
                android.Manifest.permission.REQUEST_DELETE_PACKAGES, caller.uid)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException(callerPackageName + " (uid " + caller.uid
                    + ") needs " + android.Manifest.permission.DELETE_PACKAGES + " or "
                    + android.Manifest.permission.REQUEST_DELETE_PACKAGES);
        }
        Intent ask = requests.uninstallIntent(caller.uid, target, statusReceiver);
        Slog.i(TAG, "uninstall of " + target + " by " + caller.packageName
                + ": waits for the user");
        long ident = Binder.clearCallingIdentity();
        try {
            InstallRequests.sendPending(statusReceiver, caller.uid, 0, target, ask);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }
}
