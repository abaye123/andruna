package org.andruna.server;

import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.IPackageInstaller;
import android.content.pm.IPackageInstallerCallback;
import android.content.pm.IPackageInstallerSession;
import android.content.pm.PackageItemInfo;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.content.pm.ParceledListSlice;
import android.content.pm.VersionedPackage;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Binder;
import android.os.Environment;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.ParcelableException;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.text.TextUtils;
import android.util.Slog;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

import org.andruna.server.gen.UnsupportedIPackageInstaller;
import org.andruna.server.gen.UnsupportedIPackageInstallerSession;

/**
 * The installer behind {@code PackageManager.getPackageInstaller()}
 * (ADR 0211). An app's session is kept by {@link InstallSessions}, also
 * across starts of the system server; its files are staged by sysd
 * ({@code INSTALL_WRITE}) and written by the app through their descriptor
 * (Android's {@code fw.revocable_fd} mode). A commit answers {@code STATUS_PENDING_USER_ACTION} with
 * the intent that confirms it; when the app starts that intent,
 * {@link InstallRequests} asks sysd to install ({@code INSTALL_COMMIT}),
 * which shows the confirmation, and the status receiver gets the final
 * status. {@code uninstall} answers {@code STATUS_PENDING_USER_ACTION} with
 * an uninstall intent the same way.
 *
 * <p>A partial session ({@code MODE_INHERIT_EXISTING}) adds to the
 * installed app; a multi-package one installs its children together or none
 * of them, and only its own receiver is told.
 *
 * <p>Staged sessions are refused at createSession with
 * {@code IllegalArgumentException}. {@code setDontKillApp} is accepted and
 * reported, and the app that is replaced is stopped anyway: its files
 * cannot change while it runs.
 */
public final class PackageInstallerService extends UnsupportedIPackageInstaller {
    private static final String TAG = "AndrunaPackageInstaller";

    private final Coverage mCoverage;
    private final RemoteCallbackList<IPackageInstallerCallback> mCallbacks =
            new RemoteCallbackList<>();
    private volatile Control mControl;
    private volatile InstallRequests mRequests;
    private volatile PackageManagerService mPackages;
    private final InstallSessions mSessions = new InstallSessions(
            new File(Environment.getDataSystemDirectory(), "install-sessions.bin"),
            System::currentTimeMillis);
    /** The sessions apps opened, by id. */
    private final Map<Integer, Session> mOpen = new HashMap<>();
    /** The sessions of earlier starts are read. */
    private final Object mLoadLock = new Object();
    private boolean mLoaded;
    /** sysd was told which sessions there are. */
    private final Object mSyncLock = new Object();
    private boolean mSynced;

    public PackageInstallerService() {
        super(Permissions.Enforcer.INSTANCE);
        mCoverage = new Coverage("package_installer", getClass(), IPackageInstaller.Stub.class);
    }

    /** Serves sessions from now on: who runs as which uid, and the requests. */
    void start(Control control, InstallRequests requests, PackageManagerService packages) {
        mPackages = packages;
        mControl = control;
        mRequests = requests;
        requests.setInstaller(this);
        // Files nobody claims go also when no app asks for its sessions.
        Thread t = new Thread(this::tryReady, "andruna-install-sessions");
        t.setDaemon(true);
        t.start();
    }

    private void load() {
        synchronized (mLoadLock) {
            if (!mLoaded) {
                try {
                    for (String lost : mSessions.load()) {
                        Slog.w(TAG, lost);
                    }
                } catch (IOException e) {
                    throw new IllegalStateException("The install sessions cannot be read now", e);
                }
                mLoaded = true;
            }
        }
    }

    /** {@link #ready} for what needs no session: a failure is told only. */
    void tryReady() {
        try {
            ready();
        } catch (IllegalStateException e) {
            Slog.w(TAG, e.getMessage() + ": " + e.getCause());
        }
    }

    /**
     * Before the first use of a session: the kept ones are read, and sysd
     * said which still have their files. When it cannot be asked, that is
     * tried again at the next use. Fails while the kept ones cannot be
     * read: sysd is not told that there are none.
     */
    void ready() {
        load();
        InstallRequests requests = mRequests;
        if (requests == null) {
            return;
        }
        synchronized (mSyncLock) {
            if (mSynced) {
                return;
            }
            long ident = Binder.clearCallingIdentity();
            try {
                List<InstallSessions.Entry> kept = mSessions.all();
                for (InstallSessions.Entry e : mSessions.retain(kept, requests.sync(kept))) {
                    Slog.w(TAG, "session " + e.id + " of " + e.packageName
                            + " is dropped: its files or its app are gone");
                    // Its own can be there when another of its install's are gone.
                    InstallRequests.abandonQuietly(caller(e), e.id);
                }
                mSynced = true;
            } catch (IOException | RuntimeException e) {
                Slog.w(TAG, "sysd does not say which sessions it has: " + e);
            } finally {
                Binder.restoreCallingIdentity(ident);
            }
        }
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

    /** The largest side of an icon that is kept. */
    private static final int MAX_ICON = 512;

    /** {@code icon} as a PNG to keep; null without one. */
    private static byte[] png(Bitmap icon) {
        if (icon == null) {
            return null;
        }
        try {
            int side = Math.max(icon.getWidth(), icon.getHeight());
            Bitmap b = side <= MAX_ICON ? icon : Bitmap.createScaledBitmap(icon,
                    Math.max(1, icon.getWidth() * MAX_ICON / side),
                    Math.max(1, icon.getHeight() * MAX_ICON / side), true);
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            return b.compress(Bitmap.CompressFormat.PNG, 100, out) ? out.toByteArray() : null;
        } catch (RuntimeException e) {
            Slog.w(TAG, "a session's icon is not kept: " + e);
            return null;
        }
    }

    /** As Android cuts it. */
    private static String label(String label) {
        return TextUtils.trimToSize(label, PackageItemInfo.MAX_SAFE_LABEL_LENGTH);
    }

    private static InstallSessions.Params params(PackageInstaller.SessionParams from) {
        InstallSessions.Params p = new InstallSessions.Params();
        p.mode = from.mode;
        p.installFlags = from.installFlags;
        p.installLocation = from.installLocation;
        p.installReason = from.installReason;
        p.installScenario = from.installScenario;
        p.sizeBytes = from.sizeBytes;
        p.appPackageName = from.appPackageName;
        p.appLabel = label(from.appLabel);
        p.appIcon = png(from.appIcon);
        p.originatingUri = from.originatingUri != null ? from.originatingUri.toString() : null;
        p.originatingUid = from.originatingUid;
        p.referrerUri = from.referrerUri != null ? from.referrerUri.toString() : null;
        p.multiPackage = from.isMultiPackage;
        p.packageSource = from.packageSource;
        p.requireUserAction = from.requireUserAction;
        p.enabledSettingPersistent = from.applicationEnabledSettingPersistent;
        return p;
    }

    private static PackageInstaller.SessionInfo info(InstallSessions.Entry e) {
        InstallSessions.Params p = e.params;
        PackageInstaller.SessionInfo i = new PackageInstaller.SessionInfo();
        i.sessionId = e.id;
        i.userId = Packages.USER;
        i.installerPackageName = e.packageName;
        i.installerUid = e.uid;
        i.progress = e.progress;
        i.sealed = e.sealed;
        i.active = e.committed && !e.finished;
        i.isCommitted = e.committed;
        i.mode = p.mode;
        i.installReason = p.installReason;
        i.installScenario = p.installScenario;
        i.sizeBytes = p.sizeBytes;
        i.appPackageName = p.appPackageName;
        i.appIcon = p.appIcon != null
                ? BitmapFactory.decodeByteArray(p.appIcon, 0, p.appIcon.length) : null;
        i.appLabel = p.appLabel;
        i.installLocation = p.installLocation;
        i.originatingUri = p.originatingUri != null ? Uri.parse(p.originatingUri) : null;
        i.originatingUid = p.originatingUid;
        i.referrerUri = p.referrerUri != null ? Uri.parse(p.referrerUri) : null;
        i.installFlags = p.installFlags;
        i.isMultiPackage = p.multiPackage;
        i.parentSessionId = e.parent;
        i.childSessionIds = e.children.stream().mapToInt(Integer::intValue).toArray();
        i.createdMillis = e.created;
        i.updatedMillis = e.updated;
        i.requireUserAction = p.requireUserAction;
        i.packageSource = p.packageSource;
        i.pendingUserActionReason = PackageInstaller.REASON_CONFIRM_PACKAGE_CHANGE;
        return i;
    }

    /** One app's install session, as the app has it open. */
    final class Session extends UnsupportedIPackageInstallerSession {
        final InstallSessions.Entry entry;

        Session(InstallSessions.Entry entry) {
            super(Permissions.Enforcer.INSTANCE);
            this.entry = entry;
        }

        private void checkOwner() {
            if (Binder.getCallingUid() != entry.uid
                    && Binder.getCallingUid() >= android.os.Process.FIRST_APPLICATION_UID) {
                throw new SecurityException("Caller has no access to session " + entry.id);
            }
        }

        @Override
        public void setClientProgress(float p) {
            checkOwner();
            synchronized (mSessions) {
                entry.progress = p;
            }
        }

        @Override
        public void addClientProgress(float p) {
            checkOwner();
            synchronized (mSessions) {
                entry.progress += p;
            }
        }

        @Override
        public String[] getNames() {
            checkOwner();
            synchronized (mSessions) {
                return entry.names.toArray(new String[0]);
            }
        }

        /**
         * The file sysd staged, which the app writes itself: Android's
         * revocable descriptor mode (fw.revocable_fd, set for every app; the
         * socket of a FileBridge cannot cross Andruna's binder).
         */
        @Override
        public ParcelFileDescriptor openWrite(String name, long offsetBytes, long lengthBytes) {
            checkOwner();
            mSessions.checkOpen(entry, "openWrite");
            try {
                return stage(name, offsetBytes, lengthBytes);
            } catch (IOException e) {
                throw new ParcelableException(e);
            }
        }

        @Override
        public void write(String name, long offsetBytes, long lengthBytes,
                ParcelFileDescriptor fd) {
            checkOwner();
            mSessions.checkOpen(entry, "write");
            try (ParcelFileDescriptor source = fd;
                    ParcelFileDescriptor target = stage(name, offsetBytes, lengthBytes);
                    InputStream in = new FileInputStream(source.getFileDescriptor());
                    OutputStream out = new InstallRules.LimitedOutput(
                            new FileOutputStream(target.getFileDescriptor()),
                            InstallRules.MAX_BYTES - offsetBytes,
                            "larger than an install may be")) {
                // As on Android, no more than the length given is read.
                InstallRules.copy(in, out, lengthBytes >= 0 ? lengthBytes : Long.MAX_VALUE);
            } catch (IOException e) {
                throw new ParcelableException(e);
            }
        }

        private ParcelFileDescriptor stage(String name, long offset, long length)
                throws IOException {
            if (offset < 0) {
                throw new IllegalArgumentException("Writing from offset " + offset);
            }
            ready();
            ParcelFileDescriptor pfd = InstallRequests.write(caller(entry), entry.id, name,
                    offset, Math.max(length, 0));
            mSessions.wrote(entry, name);
            return pfd;
        }

        /** An installed split the update leaves out. */
        @Override
        public void removeSplit(String splitName) {
            checkOwner();
            mSessions.removeSplit(entry, splitName);
        }

        @Override
        public void close() {
            checkOwner();
        }

        @Override
        public void abandon() {
            checkOwner();
            PackageInstallerService.this.abandon(entry);
        }

        @Override
        public void commit(IntentSender statusReceiver, boolean forTransfer) {
            checkOwner();
            Objects.requireNonNull(statusReceiver);
            if (forTransfer) {
                // Only an app with INSTALL_PACKAGES gets a session of another.
                throw new SecurityException("commitTransferred needs "
                        + android.Manifest.permission.INSTALL_PACKAGES);
            }
            if (!mSessions.commit(entry, statusReceiver)) {
                // Android ignores a second commit.
                return;
            }
            Intent confirm = new Intent(InstallRules.ACTION_CONFIRM_INSTALL)
                    .setPackage(InstallRules.PACKAGE)
                    .putExtra(PackageInstaller.EXTRA_SESSION_ID, entry.id);
            Slog.i(TAG, "session " + entry.id + " of " + entry.packageName
                    + " committed: waits for the user");
            InstallRequests.sendPending(statusReceiver, entry.uid, entry.id,
                    entry.params.appPackageName, confirm);
        }

        /**
         * As Android's, a session goes only to a package with
         * INSTALL_PACKAGES. No package has it here: Andruna's own ones
         * install from no session, and an app cannot get it.
         */
        @Override
        public void transfer(String packageName) {
            if (TextUtils.isEmpty(packageName)) {
                throw new IllegalArgumentException();
            }
            checkOwner();
            PackageManagerService pm = mPackages;
            if (pm == null || pm.getApplicationInfo(packageName, 0, Packages.USER) == null) {
                throw new ParcelableException(
                        new PackageManager.NameNotFoundException(packageName));
            }
            throw new SecurityException("Destination package " + packageName
                    + " does not have the " + android.Manifest.permission.INSTALL_PACKAGES
                    + " permission");
        }

        @Override
        public boolean isMultiPackage() {
            return entry.params.multiPackage;
        }

        @Override
        public int[] getChildSessionIds() {
            synchronized (mSessions) {
                return entry.children.stream().mapToInt(Integer::intValue).toArray();
            }
        }

        @Override
        public void addChildSessionId(int sessionId) {
            checkOwner();
            mSessions.addChild(entry, sessionId);
        }

        @Override
        public void removeChildSessionId(int sessionId) {
            checkOwner();
            mSessions.removeChild(entry, sessionId);
        }

        @Override
        public int getParentSessionId() {
            synchronized (mSessions) {
                return entry.parent;
            }
        }

        @Override
        public boolean isStaged() {
            return false;
        }

        @Override
        public int getInstallFlags() {
            return entry.params.installFlags;
        }

        @Override
        public void seal() {
            checkOwner();
            mSessions.seal(entry);
        }

        @Override
        public boolean isApplicationEnabledSettingPersistent() {
            return entry.params.enabledSettingPersistent;
        }

        @Override
        public boolean isRequestUpdateOwnership() {
            return (entry.params.installFlags
                    & PackageManager.INSTALL_REQUEST_UPDATE_OWNERSHIP) != 0;
        }
    }

    // --- the installer ---------------------------------------------------------------

    private static BrokerCodec.Caller caller(InstallSessions.Entry e) {
        return new BrokerCodec.Caller(e.uid, e.packageName);
    }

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
        if (params.isStaged) {
            Missing.count(caller.uid, "package_installer.createSession.staged");
            throw new IllegalArgumentException("Staged sessions are not supported");
        }
        if (params.mode != PackageInstaller.SessionParams.MODE_FULL_INSTALL
                && params.mode != PackageInstaller.SessionParams.MODE_INHERIT_EXISTING) {
            throw new IllegalArgumentException("Invalid install mode: " + params.mode);
        }
        ready();
        InstallSessions.Params kept = params(params);
        InstallSessions.Entry s;
        synchronized (mSessions) {
            int id;
            do {
                id = requests.newId();
            } while (mSessions.exists(id));
            s = mSessions.create(id, caller.packageName, caller.uid, kept);
        }
        Slog.i(TAG, (kept.multiPackage ? "multi-package session " : "session ") + s.id
                + " created by " + caller.packageName
                + (params.appPackageName != null ? " for " + params.appPackageName : ""));
        broadcast(cb -> cb.onSessionCreated(s.id), caller.uid);
        return s.id;
    }

    private InstallSessions.Entry own(int sessionId) {
        ready();
        InstallSessions.Entry s = mSessions.get(sessionId);
        int uid = Binder.getCallingUid();
        if (s == null || (s.uid != uid && uid >= android.os.Process.FIRST_APPLICATION_UID)) {
            throw new SecurityException("Caller has no access to session " + sessionId);
        }
        return s;
    }

    @Override
    public IPackageInstallerSession openSession(int sessionId) {
        InstallSessions.Entry s = own(sessionId);
        synchronized (mOpen) {
            Session open = mOpen.get(sessionId);
            if (open == null || open.entry != s) {
                open = new Session(s);
                mOpen.put(sessionId, open);
            }
            return open;
        }
    }

    @Override
    public void abandonSession(int sessionId) {
        abandon(own(sessionId));
    }

    @Override
    public void updateSessionAppLabel(int sessionId, String appLabel) {
        mSessions.setLabel(own(sessionId), label(appLabel));
    }

    @Override
    public void updateSessionAppIcon(int sessionId, Bitmap appIcon) {
        mSessions.setIcon(own(sessionId), png(appIcon));
    }

    private void abandon(InstallSessions.Entry s) {
        List<InstallSessions.Entry> all = mSessions.abandon(s);
        abandoned(all);
        // Its commit has a result too, as on Android. While the user is
        // asked, finished() sends the one of that answer.
        if (!all.isEmpty() && s.receiver != null) {
            InstallRequests.sendStatus((IntentSender) s.receiver, s.uid, s.id,
                    new InstallRequests.Outcome(PackageManager.INSTALL_FAILED_ABORTED, null,
                            "Session was abandoned"), false);
        }
    }

    /** Their apps, or Android, gave these up: their files go. */
    private void abandoned(List<InstallSessions.Entry> all) {
        long ident = Binder.clearCallingIdentity();
        try {
            for (InstallSessions.Entry s : all) {
                InstallRequests.abandonQuietly(caller(s), s.id);
                Slog.i(TAG, "session " + s.id + " of " + s.packageName + " abandoned");
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        ended(all, false);
    }

    private void ended(List<InstallSessions.Entry> all, boolean installed) {
        for (InstallSessions.Entry s : all) {
            synchronized (mOpen) {
                mOpen.remove(s.id);
            }
            broadcast(cb -> cb.onSessionFinished(s.id, installed), s.uid);
        }
    }

    /**
     * The committed session {@code id} of {@code uid} that waits for the
     * user, once: null when there is none or it is confirmed already.
     */
    InstallSessions.Entry confirming(int id, int uid) {
        ready();
        return mSessions.confirming(id, uid);
    }

    /** What the committed session {@code s} installs. */
    List<BrokerCodec.InstallPart> parts(InstallSessions.Entry s) {
        List<BrokerCodec.InstallPart> out = new ArrayList<>();
        synchronized (mSessions) {
            for (InstallSessions.Entry e : mSessions.parts(s)) {
                out.add(new BrokerCodec.InstallPart(e.id,
                        e.params.appPackageName != null ? e.params.appPackageName : "",
                        e.params.mode == PackageInstaller.SessionParams.MODE_INHERIT_EXISTING,
                        new ArrayList<>(e.removed)));
            }
        }
        return out;
    }

    /** sysd answered the commit of {@code s}: the app's receiver gets the status. */
    void finished(InstallSessions.Entry s, InstallRequests.Outcome o) {
        List<InstallSessions.Entry> all = mSessions.end(s);
        InstallRequests.sendStatus((IntentSender) s.receiver, s.uid, s.id, o, false);
        ended(all, o.legacy == PackageManager.INSTALL_SUCCEEDED);
    }

    /** A package was removed: its sessions go too. */
    Map<String, Integer> forgetPackage(String packageName) {
        try {
            load();
        } catch (IllegalStateException e) {
            // sysd says later that the app of these is gone.
            Slog.w(TAG, e.getMessage() + ": " + e.getCause());
            return Map.of("install-sessions", 0);
        }
        List<InstallSessions.Entry> gone = mSessions.forget(packageName);
        abandoned(gone);
        return Map.of("install-sessions", gone.size());
    }

    @Override
    public PackageInstaller.SessionInfo getSessionInfo(int sessionId) {
        ready();
        int uid = Binder.getCallingUid();
        synchronized (mSessions) {
            InstallSessions.Entry s = mSessions.get(sessionId);
            // Android shows a session to its installer (and to the system).
            return s != null
                    && (s.uid == uid || uid < android.os.Process.FIRST_APPLICATION_UID)
                    ? info(s) : null;
        }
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

    /** The sessions {@code uid} sees, without the children of others, as on Android. */
    private List<PackageInstaller.SessionInfo> sessionsOf(int uid) {
        ready();
        List<PackageInstaller.SessionInfo> out = new ArrayList<>();
        synchronized (mSessions) {
            for (InstallSessions.Entry s : mSessions.all()) {
                if (s.parent == InstallSessions.INVALID_ID && (s.uid == uid
                        || uid < android.os.Process.FIRST_APPLICATION_UID)) {
                    out.add(info(s));
                }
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
