package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.content.res.AssetFileDescriptor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.util.Slog;

import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Function;

/**
 * Installs and uninstalls that apps ask for (ADR 0211). An app asks in one
 * of three ways, which all end in sysd's {@code INSTALL_COMMIT} or
 * {@code UNINSTALL}: sysd shows the confirmation in the manager's window,
 * verifies and installs with andruna-pkg, and answers with Android's legacy
 * code.
 *
 * <ul>
 * <li>An intent with an APK ({@code ACTION_INSTALL_PACKAGE}, or
 * {@code ACTION_VIEW} of an APK): the system server reads the
 * {@code content://} address as the app (only an address the app may read
 * itself) into a session file sysd staged, commits it, and gives the
 * activity that asked its result. A {@code file://} address of an app below
 * API 24 is copied by sysd, from the app's own files only.</li>
 * <li>A {@link PackageInstaller} session ({@link PackageInstallerService}):
 * the app writes the files; its commit answers
 * {@code STATUS_PENDING_USER_ACTION} with the intent that confirms it, and
 * the start of that intent commits, after which the app's status receiver
 * gets the final status.</li>
 * <li>An uninstall: {@code ACTION_DELETE} or
 * {@code ACTION_UNINSTALL_PACKAGE}, or {@code PackageInstaller.uninstall},
 * which answers {@code STATUS_PENDING_USER_ACTION} the same way.</li>
 * </ul>
 *
 * <p>Every request resolves to the activity of the system package
 * {@link InstallRules#PACKAGE}; the activity that asked is paused meanwhile,
 * as behind the package installer's activity on Android.
 */
final class InstallRequests {
    private static final String TAG = "AndrunaInstalls";
    /** PackageInstaller.EXTRA_LEGACY_STATUS. */
    static final String EXTRA_LEGACY_STATUS = "android.content.pm.extra.LEGACY_STATUS";
    /** Links an uninstall intent to the status receiver of PackageInstaller.uninstall. */
    static final String EXTRA_UNINSTALL_REQUEST = "org.andruna.extra.UNINSTALL_REQUEST";

    /** The activity manager's side of a request. */
    interface Activities {
        /** Pauses {@code page} behind the confirmation; false when it finished. */
        boolean hold(ActivityTaskManagerService.ActivityRecord page);

        void release(ActivityTaskManagerService.ActivityRecord page);

        void deliverResult(ActivityTaskManagerService.ActivityRecord r, String who,
                int requestCode, int resultCode, Intent data);
    }

    private final Control mControl;
    private final UriGrants mUriGrants;
    private final ContentReads mReads;
    private volatile Activities mActivities;
    private volatile PackageInstallerService mInstaller;
    private final SecureRandom mRandom = new SecureRandom();
    /** The status receivers of uninstalls waiting for their intent, by request. */
    private final Map<Integer, Uninstall> mUninstalls = new HashMap<>();
    /** The sessions of installs by intent, with who asked. */
    private final Map<Integer, BrokerCodec.Caller> mIntents = new HashMap<>();

    private static final class Uninstall {
        final int uid;
        final String packageName;
        final IntentSender receiver;

        Uninstall(int uid, String packageName, IntentSender receiver) {
            this.uid = uid;
            this.packageName = packageName;
            this.receiver = receiver;
        }
    }

    InstallRequests(Control control, UriGrants uriGrants,
            Function<String, ContentProviderHolder> providers) {
        mControl = control;
        mUriGrants = uriGrants;
        mReads = new ContentReads(uriGrants, providers);
    }

    void setActivities(Activities a) {
        mActivities = a;
    }

    void setInstaller(PackageInstallerService installer) {
        mInstaller = installer;
    }

    /** A new session id or uninstall request: positive, random. */
    int newId() {
        synchronized (mRandom) {
            return 1 + mRandom.nextInt(Integer.MAX_VALUE - 1);
        }
    }

    /** What {@code intent} asks ({@link InstallRules#kind}). */
    static int kind(Intent intent, String resolvedType) {
        if (intent == null || intent.getSelector() != null) {
            return InstallRules.NONE;
        }
        Uri data = intent.getData();
        String type = intent.getType() != null ? intent.getType() : resolvedType;
        return InstallRules.kind(intent.getAction(), type, data != null ? data.getScheme() : null,
                intent.getComponent() != null ? intent.getComponent().getPackageName() : null,
                intent.getPackage());
    }

    /**
     * Starts the request {@code intent} of the app {@code uid}; {@code page}
     * is its activity the confirmation opens in front of (or null),
     * {@code result} the one that gets the result ({@code requestCode} at
     * least 0), or null. Returns at once; the request waits for the user on
     * a thread of its own.
     */
    int start(int uid, String packageName, Intent intent, String resolvedType,
            ActivityTaskManagerService.ActivityRecord page,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        int kind = kind(intent, resolvedType);
        Request r = new Request(new BrokerCodec.Caller(uid, packageName), intent, page, result,
                resultWho, requestCode);
        if (kind == InstallRules.CONFIRM) {
            int id = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
            PackageInstallerService installer = mInstaller;
            InstallSessions.Entry s = installer != null ? installer.confirming(id, uid) : null;
            if (s == null) {
                Slog.w(TAG, "confirmation of session " + id + " from " + packageName
                        + ": no committed session of the app waits for it");
                deliver(r, InstallRules.RESULT_CANCELED, null);
                return android.app.ActivityManager.START_INTENT_NOT_RESOLVED;
            }
            r.session = s;
        }
        if (page != null && mActivities != null && !mActivities.hold(page)) {
            r.page = null;
        }
        Slog.i(TAG, intent.getAction() + " from " + packageName + " (request " + requestCode
                + ")");
        Thread t = new Thread(() -> {
            try {
                switch (kind) {
                    case InstallRules.INSTALL -> installIntent(r);
                    case InstallRules.CONFIRM -> confirmSession(r);
                    default -> uninstallIntent(r);
                }
            } catch (RuntimeException e) {
                Slog.w(TAG, intent.getAction() + " from " + packageName + " failed", e);
                deliver(r, InstallRules.RESULT_CANCELED, null);
            } finally {
                if (r.page != null && mActivities != null) {
                    mActivities.release(r.page);
                }
            }
        }, "andruna-install-" + packageName);
        t.setDaemon(true);
        t.start();
        return android.app.ActivityManager.START_SUCCESS;
    }

    /** One started request. */
    private static final class Request {
        final BrokerCodec.Caller caller;
        final Intent intent;
        ActivityTaskManagerService.ActivityRecord page;
        final ActivityTaskManagerService.ActivityRecord result;
        final String resultWho;
        final int requestCode;
        InstallSessions.Entry session;

        Request(BrokerCodec.Caller caller, Intent intent,
                ActivityTaskManagerService.ActivityRecord page,
                ActivityTaskManagerService.ActivityRecord result, String resultWho,
                int requestCode) {
            this.caller = caller;
            this.intent = intent;
            this.page = page;
            this.result = result;
            this.resultWho = resultWho;
            this.requestCode = requestCode;
        }
    }

    /** How a call to sysd ended: Android's legacy code, the package, a message. */
    static class Outcome {
        final int legacy;
        final String packageName;
        final String message;
        /** The packages that were installed. */
        List<String> installed = List.of();

        Outcome(int legacy, String packageName, String message) {
            this.legacy = legacy;
            this.packageName = packageName != null ? packageName : "";
            this.message = message != null ? message : "";
        }
    }

    /**
     * An intent's APK that was not staged (Android's aborted staging): the
     * app gets RESULT_FIRST_USER with the code also without
     * EXTRA_RETURN_RESULT; {@code told}: the user is told too (a file that
     * cannot be opened, Android's "problem parsing the package").
     */
    static final class NotStaged extends Outcome {
        final boolean told;

        NotStaged(int legacy, String message, boolean told) {
            super(legacy, null, message);
            this.told = told;
        }
    }

    // --- installs by intent ----------------------------------------------------------

    private void installIntent(Request r) {
        Uri uri = r.intent.getData();
        Outcome o;
        boolean file = InstallRules.isFile(uri.getScheme());
        if (!file && !InstallRules.isContent(uri.getScheme())) {
            o = new NotStaged(PackageManager.INSTALL_FAILED_INVALID_URI,
                    "an APK is not installed from " + uri.getScheme(), false);
        } else {
            int session = newId();
            synchronized (mIntents) {
                mIntents.put(session, r.caller);
            }
            try {
                mInstaller.tryReady();
                o = file ? copyFile(r.caller, uri, session) : copy(r.caller, uri, session);
                if (o == null) {
                    o = commit(r.caller, session, true, List.of(
                            new BrokerCodec.InstallPart(session, "", false, List.of())));
                }
            } finally {
                abandonQuietly(r.caller, session);
                synchronized (mIntents) {
                    mIntents.remove(session);
                }
            }
        }
        log(r.caller, "install of " + uri, o);
        boolean returnResult = r.intent.getBooleanExtra(Intent.EXTRA_RETURN_RESULT, false);
        Intent data = null;
        int resultCode;
        if (o instanceof NotStaged n) {
            if (n.told) {
                tell(r.caller, n);
            }
            data = new Intent().putExtra(Intent.EXTRA_INSTALL_RESULT, o.legacy);
            resultCode = InstallRules.RESULT_FIRST_USER;
        } else {
            if (InstallRules.toldToUser(returnResult, o.legacy)) {
                tell(r.caller, o);
            }
            if (returnResult) {
                data = new Intent().putExtra(Intent.EXTRA_INSTALL_RESULT, o.legacy);
            }
            resultCode = InstallRules.resultCode(returnResult, false, o.legacy);
        }
        deliver(r, resultCode, data);
    }

    /**
     * Tells the user that the install failed (the manager's "App not
     * installed"), and returns once the user closed the message.
     */
    private static void tell(BrokerCodec.Caller caller, Outcome o) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_FAILED, caller);
        m.status = PackageManager.installStatusToPublicStatus(o.legacy);
        m.name = o.packageName;
        try {
            broker().call(m, 0);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "the failed install of " + caller.packageName + " was not shown: "
                    + e.getMessage());
        }
    }

    /**
     * Copies the APK at {@code uri} into file {@code base.apk} of
     * {@code session}; null when it was copied, else why not.
     */
    private Outcome copy(BrokerCodec.Caller caller, Uri uri, int session) {
        // As Android's installer, whose read of an address the app may not
        // read fails with a SecurityException: not staged, not told.
        if (uri.getAuthority() == null
                || !mUriGrants.checkFull(uri, caller.uid, Intent.FLAG_GRANT_READ_URI_PERMISSION)) {
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_APK,
                    caller.packageName + " may not read " + uri, false);
        }
        AssetFileDescriptor opened;
        try {
            opened = mReads.open(caller, uri, "install.intent.systemProvider");
        } catch (IOException | RuntimeException | android.os.RemoteException e) {
            // Android's installer tells the user when the file cannot be
            // opened ("problem parsing the package").
            Slog.w(TAG, "cannot open an APK for " + caller.packageName + ": "
                    + e.getClass().getSimpleName());
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_APK,
                    "cannot open " + uri + ": " + e.getMessage(), !(e instanceof SecurityException));
        }
        if (opened == null) {
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_APK,
                    uri + " opened nothing", true);
        }
        try (AssetFileDescriptor fd = opened;
                InputStream in = fd.createInputStream();
                ParcelFileDescriptor out = write(caller, session, "base.apk", 0,
                        Math.max(fd.getLength(), 0));
                OutputStream os = new InstallRules.LimitedOutput(
                        new FileOutputStream(out.getFileDescriptor()), InstallRules.MAX_BYTES,
                        "larger than an install may be")) {
            in.transferTo(os);
            os.flush();
            return null;
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot read an APK for " + caller.packageName + ": "
                    + e.getClass().getSimpleName());
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_APK,
                    "cannot read " + uri + ": " + e.getMessage(), false);
        }
    }

    /**
     * Has sysd copy the APK at the {@code file://} address {@code uri} into
     * {@code session}, when it is one of the app's own files and the app is
     * below API 24; null when it was copied, else why not. An app for API 24
     * gets FileUriExposedException from Android before the intent leaves it.
     */
    private static Outcome copyFile(BrokerCodec.Caller caller, Uri uri, int session) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_COPY, caller);
        m.request = session & 0xFFFFFFFFL;
        m.path = uri.getPath() != null ? uri.getPath() : "";
        try {
            broker().call(m, 0);
            return null;
        } catch (SecurityException e) {
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_URI, e.getMessage(),
                    false);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot read an APK for " + caller.packageName + ": "
                    + e.getClass().getSimpleName());
            return new NotStaged(PackageManager.INSTALL_FAILED_INVALID_APK, e.getMessage(),
                    e instanceof FileNotFoundException);
        }
    }

    // --- sysd ------------------------------------------------------------------------

    private static Broker broker() throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        return b;
    }

    /**
     * File {@code name} of {@code session}, created by sysd when it is not
     * there, for writing {@code length} bytes (0: not known) from
     * {@code offset}.
     */
    static ParcelFileDescriptor write(BrokerCodec.Caller caller, int session, String name,
            long offset, long length) throws IOException {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_WRITE, caller);
        m.request = session & 0xFFFFFFFFL;
        m.name = name;
        m.offset = offset;
        m.length = length;
        BrokerCodec.Message r = broker().call(m, Broker.CALL_TIMEOUT_MS);
        if (r.kind != BrokerCodec.HANDLE) {
            throw new IOException("sysd answered " + r.kind + " to a session file");
        }
        return Broker.adopt(r, "w");
    }

    /**
     * Tells sysd the sessions of this start, {@code kept} and those of
     * intents; returns the ids of those sysd still has. sysd deletes the
     * files of all others.
     */
    Set<Integer> sync(List<InstallSessions.Entry> kept) throws IOException {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_SYNC,
                new BrokerCodec.Caller(Process.SYSTEM_UID, Packages.FRAMEWORK));
        m.kept = new ArrayList<>();
        for (InstallSessions.Entry e : kept) {
            m.kept.add(new BrokerCodec.KeptInstall(new BrokerCodec.Caller(e.uid, e.packageName),
                    e.id, !e.names.isEmpty()));
        }
        synchronized (mIntents) {
            mIntents.forEach((id, caller) ->
                    m.kept.add(new BrokerCodec.KeptInstall(caller, id, false)));
        }
        BrokerCodec.Message r = broker().call(m, Broker.CALL_TIMEOUT_MS);
        if (r.kind != BrokerCodec.INSTALL_SESSIONS) {
            throw new IOException("sysd answered " + r.kind + " to the kept sessions");
        }
        return new HashSet<>(r.sessions);
    }

    /**
     * Commits {@code session}, whose files are those of {@code parts}, after
     * the user's answer (no time limit: the user decides).
     */
    Outcome commit(BrokerCodec.Caller caller, int session, boolean intent,
            List<BrokerCodec.InstallPart> parts) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_COMMIT, caller);
        m.request = session & 0xFFFFFFFFL;
        m.flag = intent;
        m.parts = parts;
        long lines = mControl.installerLines();
        Outcome o = result(m, false);
        for (String p : o.installed) {
            // As on Android, the app sees the package once it is told.
            if (!mControl.awaitInstallerLine(p, lines, ANNOUNCE_MS)) {
                Slog.w(TAG, p + " installed; its announcement did not come in "
                        + ANNOUNCE_MS + " ms");
            }
        }
        return o;
    }

    /** How long a result waits for sysd's announcement of the installed package. */
    private static final long ANNOUNCE_MS = 10_000;

    static void abandonQuietly(BrokerCodec.Caller caller, int session) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.INSTALL_ABANDON, caller);
        m.request = session & 0xFFFFFFFFL;
        try {
            broker().call(m, Broker.CALL_TIMEOUT_MS);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "abandon of a session of " + caller.packageName + ": " + e.getMessage());
        }
    }

    static Outcome uninstall(BrokerCodec.Caller caller, String packageName) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.UNINSTALL, caller);
        m.name = packageName;
        return result(m, true);
    }

    private static Outcome result(BrokerCodec.Message call, boolean delete) {
        try {
            BrokerCodec.Message r = broker().call(call, 0);
            if (r.kind != BrokerCodec.INSTALL_RESULT) {
                throw new IOException("sysd answered " + r.kind);
            }
            Outcome o = new Outcome(r.status, r.name, r.message);
            o.installed = r.installed;
            return o;
        } catch (IOException | RuntimeException e) {
            return new Outcome(delete ? PackageManager.DELETE_FAILED_INTERNAL_ERROR
                    : PackageManager.INSTALL_FAILED_INTERNAL_ERROR, null, e.getMessage());
        }
    }

    // --- sessions --------------------------------------------------------------------

    private void confirmSession(Request r) {
        InstallSessions.Entry s = r.session;
        Outcome o;
        try {
            o = commit(r.caller, s.id, false, mInstaller.parts(s));
        } catch (RuntimeException e) {
            // The app gets its one result whatever happens here.
            o = new Outcome(PackageManager.INSTALL_FAILED_INTERNAL_ERROR, null, e.toString());
        }
        log(r.caller, "session " + s.id, o);
        try {
            deliver(r, InstallRules.RESULT_CANCELED, null);
        } finally {
            mInstaller.finished(s, o);
        }
    }

    /**
     * Sends the status of an install or uninstall to {@code receiver}, as
     * the app {@code uid} would get it from Android's installer.
     */
    static void sendStatus(IntentSender receiver, int uid, int sessionId, Outcome o,
            boolean delete) {
        Intent fillIn = new Intent();
        if (sessionId > 0) {
            fillIn.putExtra(PackageInstaller.EXTRA_SESSION_ID, sessionId);
        }
        int status = delete ? PackageManager.deleteStatusToPublicStatus(o.legacy)
                : PackageManager.installStatusToPublicStatus(o.legacy);
        fillIn.putExtra(PackageInstaller.EXTRA_STATUS, status);
        fillIn.putExtra(PackageInstaller.EXTRA_STATUS_MESSAGE, delete
                ? PackageManager.deleteStatusToString(o.legacy, o.message)
                : PackageManager.installStatusToString(o.legacy, o.message));
        fillIn.putExtra(EXTRA_LEGACY_STATUS, o.legacy);
        if (!o.packageName.isEmpty()) {
            fillIn.putExtra(PackageInstaller.EXTRA_PACKAGE_NAME, o.packageName);
        }
        send(receiver, uid, fillIn);
    }

    /** Sends STATUS_PENDING_USER_ACTION with the intent the app starts to go on. */
    static void sendPending(IntentSender receiver, int uid, int sessionId, String packageName,
            Intent confirm) {
        Intent fillIn = new Intent();
        if (sessionId > 0) {
            fillIn.putExtra(PackageInstaller.EXTRA_SESSION_ID, sessionId);
        }
        if (packageName != null) {
            fillIn.putExtra(PackageInstaller.EXTRA_PACKAGE_NAME, packageName);
        }
        fillIn.putExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_PENDING_USER_ACTION);
        fillIn.putExtra(Intent.EXTRA_INTENT, confirm);
        send(receiver, uid, fillIn);
    }

    private static void send(IntentSender to, int uid, Intent fillIn) {
        IntentSenders.Sender sender = to != null ? IntentSenders.of(to.getTarget()) : null;
        if (sender == null) {
            Slog.w(TAG, "a status receiver that is not a pending intent: status not sent");
            return;
        }
        int r = sender.dispatch(0, fillIn, null, null, null, new IntentSenders.Caller(uid));
        if (r < android.app.ActivityManager.START_SUCCESS) {
            Slog.w(TAG, "the status receiver was not sent: " + r);
        }
    }

    // --- uninstalls ------------------------------------------------------------------

    /** {@code PackageInstaller.uninstall}: the intent the app starts to ask the user. */
    Intent uninstallIntent(int uid, String packageName, IntentSender receiver) {
        int id = newId();
        synchronized (mUninstalls) {
            mUninstalls.entrySet().removeIf(e -> e.getValue().uid == uid
                    && e.getValue().packageName.equals(packageName));
            mUninstalls.put(id, new Uninstall(uid, packageName, receiver));
        }
        return new Intent(InstallRules.ACTION_UNINSTALL_PACKAGE,
                Uri.fromParts("package", packageName, null))
                .setPackage(InstallRules.PACKAGE)
                .putExtra(EXTRA_UNINSTALL_REQUEST, id);
    }

    private void uninstallIntent(Request r) {
        String target = r.intent.getData().getSchemeSpecificPart();
        Uninstall pending = null;
        int id = r.intent.getIntExtra(EXTRA_UNINSTALL_REQUEST, 0);
        if (id != 0) {
            synchronized (mUninstalls) {
                Uninstall u = mUninstalls.get(id);
                if (u != null && u.uid == r.caller.uid && u.packageName.equals(target)) {
                    pending = mUninstalls.remove(id);
                }
            }
        }
        Outcome o;
        if (pending == null && !requests(r.caller,
                android.Manifest.permission.REQUEST_DELETE_PACKAGES)) {
            // Apps for Android 9 and later must request it.
            o = new Outcome(PackageManager.DELETE_FAILED_INTERNAL_ERROR, target,
                    r.caller.packageName + " does not request "
                            + android.Manifest.permission.REQUEST_DELETE_PACKAGES);
        } else {
            o = uninstall(r.caller, target);
        }
        log(r.caller, "uninstall of " + target, o);
        if (pending != null) {
            sendStatus(pending.receiver, pending.uid, 0, o, true);
        }
        boolean returnResult = r.intent.getBooleanExtra(Intent.EXTRA_RETURN_RESULT, false);
        Intent data = returnResult
                ? new Intent().putExtra(Intent.EXTRA_INSTALL_RESULT, o.legacy) : null;
        deliver(r, InstallRules.resultCode(returnResult, true, o.legacy), data);
    }

    /** Whether the caller's manifest requests {@code permission} (a normal one: granted). */
    private boolean requests(BrokerCodec.Caller caller, String permission) {
        return Permissions.check(permission, caller.uid) == PackageManager.PERMISSION_GRANTED;
    }

    /** The packages sysd removed: their pending uninstall requests go too. */
    Map<String, Integer> forgetPackage(String packageName) {
        int n;
        synchronized (mUninstalls) {
            int before = mUninstalls.size();
            mUninstalls.values().removeIf(u -> u.packageName.equals(packageName));
            n = before - mUninstalls.size();
        }
        return Map.of("uninstall-requests", n);
    }

    // --- the system package --------------------------------------------------------

    static android.content.pm.ApplicationInfo applicationInfo() {
        android.content.pm.ApplicationInfo ai = new android.content.pm.ApplicationInfo();
        ai.packageName = InstallRules.PACKAGE;
        ai.processName = "system";
        ai.uid = Process.SYSTEM_UID;
        ai.flags = android.content.pm.ApplicationInfo.FLAG_SYSTEM
                | android.content.pm.ApplicationInfo.FLAG_INSTALLED;
        ai.targetSdkVersion = android.os.Build.VERSION.SDK_INT;
        ai.minSdkVersion = android.os.Build.VERSION.SDK_INT;
        ai.enabled = true;
        ai.nonLocalizedLabel = "Package installer";
        // Part of the platform: its resources are the platform's.
        ai.sourceDir = Packages.FRAMEWORK_RES;
        ai.publicSourceDir = Packages.FRAMEWORK_RES;
        ai.dataDir = "/data/system";
        ai.credentialProtectedDataDir = "/data/system";
        ai.deviceProtectedDataDir = "/data/system";
        return ai;
    }

    static android.content.pm.PackageInfo packageInfo(int flags) {
        android.content.pm.PackageInfo pi = new android.content.pm.PackageInfo();
        pi.packageName = InstallRules.PACKAGE;
        pi.versionName = android.os.Build.VERSION.RELEASE;
        pi.setLongVersionCode(android.os.Build.VERSION.SDK_INT);
        pi.applicationInfo = applicationInfo();
        if ((flags & PackageManager.GET_ACTIVITIES) != 0) {
            pi.activities = new android.content.pm.ActivityInfo[] {activityInfo()};
        }
        PlatformPackage.sign(pi, flags);
        return pi;
    }

    static android.content.ComponentName component() {
        return new android.content.ComponentName(InstallRules.PACKAGE, InstallRules.ACTIVITY);
    }

    static android.content.pm.ActivityInfo activityInfo() {
        android.content.pm.ActivityInfo a = new android.content.pm.ActivityInfo();
        a.packageName = InstallRules.PACKAGE;
        a.name = InstallRules.ACTIVITY;
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.launchMode = android.content.pm.ActivityInfo.LAUNCH_MULTIPLE;
        a.nonLocalizedLabel = "Package installer";
        a.applicationInfo = applicationInfo();
        return a;
    }

    /** The activity as resolveActivity and queryIntentActivities report it for a request. */
    static android.content.pm.ResolveInfo resolveInfo(Intent intent, int flags) {
        android.content.pm.ResolveInfo ri = new android.content.pm.ResolveInfo();
        ri.activityInfo = activityInfo();
        ri.isDefault = true;
        ri.match = android.content.IntentFilter.MATCH_CATEGORY_TYPE;
        if ((flags & PackageManager.GET_RESOLVED_FILTER) != 0) {
            android.content.IntentFilter f = new android.content.IntentFilter(intent.getAction());
            f.addCategory(Intent.CATEGORY_DEFAULT);
            ri.filter = f;
        }
        return ri;
    }

    // --- results ---------------------------------------------------------------------

    private void deliver(Request r, int resultCode, Intent data) {
        Activities a = mActivities;
        if (a != null && r.result != null && r.requestCode >= 0) {
            a.deliverResult(r.result, r.resultWho, r.requestCode, resultCode, data);
        }
    }

    private static void log(BrokerCodec.Caller caller, String what, Outcome o) {
        Slog.i(TAG, what + " for " + caller.packageName + ": " + o.legacy
                + (o.packageName.isEmpty() ? "" : " " + o.packageName)
                + (o.message.isEmpty() ? "" : " (" + o.message + ")"));
    }
}
