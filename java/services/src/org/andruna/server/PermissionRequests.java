package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.AppOpsManager;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.provider.Settings;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/**
 * Runtime permission requests (ADR 0134): an app's {@code requestPermissions}
 * starts {@code ACTION_REQUEST_PERMISSIONS} for a result; the system server
 * answers it itself, as {@link Pickers} answers a picker. It forwards the
 * permissions to sysd ({@code PERM_REQUEST}), which asks the user (one
 * dialog per permission group, shown by the manager), stores the answers
 * and announces the package's new permissions; the results go to the
 * calling activity, which takes them through
 * onPause, onRequestPermissionsResult and onResume as when the permission
 * controller's activity finishes on Android. There is no permission
 * controller process.
 *
 * <p>The result is {@code RESULT_OK} with the permission names and a grant
 * result for each; when sysd cannot be reached every permission the app
 * does not hold already is denied.
 *
 * <p>Special app accesses (all files access, ADR 0146; drawing over other
 * apps and changing system settings, ADR 0203): an app opens the page of
 * Settings where the user allows one. Andruna has no Settings app; the
 * system server pauses the app's activity as the page would, asks sysd
 * ({@code PERM_REQUEST} with the access' permission), which shows its
 * dialog when the app requests the permission and the user has not allowed
 * it yet and keeps the answer, and then resumes the activity. The
 * activity's result is {@code RESULT_CANCELED} with no data, as the
 * settings page sets none; the app reads the answer from
 * {@code Environment.isExternalStorageManager},
 * {@code Settings.canDrawOverlays}, {@code Settings.System.canWrite} or
 * {@code PackageManager.canRequestPackageInstalls} (installing other apps,
 * ADR 0211).
 */
public final class PermissionRequests {
    private static final String TAG = "AndrunaPermissions";

    private final Control mControl;
    private final ActivityTaskManagerService mAtm;

    PermissionRequests(Control control, ActivityTaskManagerService atm) {
        mControl = control;
        mAtm = atm;
    }

    /** Whether {@code intent} is a permission request. */
    static boolean matches(Intent intent) {
        return intent != null
                && PackageManager.ACTION_REQUEST_PERMISSIONS.equals(intent.getAction());
    }

    /** The name of the page a special app access is allowed on. */
    static final String PAGE_LABEL = "Andruna";

    /** A special app access: its permission and its app op. */
    static final class Access {
        final String permission;
        final String op;

        private Access(String permission, String op) {
            this.permission = permission;
            this.op = op;
        }
    }

    private static final Access ALL_FILES = new Access(
            android.Manifest.permission.MANAGE_EXTERNAL_STORAGE,
            AppOpsManager.OPSTR_MANAGE_EXTERNAL_STORAGE);
    private static final Access OVERLAY = new Access(
            android.Manifest.permission.SYSTEM_ALERT_WINDOW,
            AppOpsManager.OPSTR_SYSTEM_ALERT_WINDOW);
    private static final Access WRITE_SETTINGS = new Access(
            android.Manifest.permission.WRITE_SETTINGS, AppOpsManager.OPSTR_WRITE_SETTINGS);
    /** Installing other apps (ADR 0211). */
    private static final Access INSTALL_APPS = new Access(
            android.Manifest.permission.REQUEST_INSTALL_PACKAGES,
            AppOpsManager.OPSTR_REQUEST_INSTALL_PACKAGES);
    /** Opening an activity at once for a notification (ADR 0237). */
    static final Access FULL_SCREEN = new Access(
            android.Manifest.permission.USE_FULL_SCREEN_INTENT,
            AppOpsManager.OPSTR_USE_FULL_SCREEN_INTENT);

    /** The special app access the settings page {@code action} is about, or null. */
    static Access access(String action) {
        if (action == null) {
            return null;
        }
        switch (action) {
            case Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION:
            case Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION:
                return ALL_FILES;
            case Settings.ACTION_MANAGE_OVERLAY_PERMISSION:
                return OVERLAY;
            case Settings.ACTION_MANAGE_WRITE_SETTINGS:
                return WRITE_SETTINGS;
            case Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES:
                return INSTALL_APPS;
            case Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT:
                return FULL_SCREEN;
            default:
                return null;
        }
    }

    /** Whether {@code intent} opens the page of a special app access. */
    static boolean matchesAccess(Intent intent) {
        return intent != null && access(intent.getAction()) != null;
    }

    /**
     * Opens the page of {@code intent}'s special app access for the app of
     * {@code source}, the activity the start comes from; {@code result} is
     * the activity that gets the result ({@code requestCode} at least 0),
     * or null. Another package's page is not opened
     * ({@code START_INTENT_NOT_RESOLVED}).
     */
    int startAccess(Intent intent,
            ActivityTaskManagerService.ActivityRecord source,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        if (source == null) {
            Slog.w(TAG, intent.getAction() + " from an app without an activity");
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        String own = source.component.getPackageName();
        Uri data = intent.getData();
        // The list of all apps: the caller's own entry. Android 11 and later
        // open that for the overlay page too, whatever its data says.
        boolean list = Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION.equals(
                intent.getAction())
                || Settings.ACTION_MANAGE_OVERLAY_PERMISSION.equals(intent.getAction());
        if (!list && data != null && !own.equals(data.getSchemeSpecificPart())) {
            Missing.count(source.uid, ActivityTaskManagerService.NAME
                    + ".startActivity.specialAccess.otherPackage");
            Slog.w(TAG, intent.getAction() + " for another package from " + own
                    + ": not started");
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        if (!mAtm.hold(source)) {
            return ActivityManager.START_CANCELED;
        }
        Access access = access(intent.getAction());
        String page = access.permission + " " + own;
        Waiter w = new Waiter(source, result, resultWho, requestCode);
        Slog.i(TAG, access.permission + " for " + source.component.flattenToShortString()
                + " (request " + requestCode + ")");
        synchronized (mPages) {
            List<Waiter> pending = mPages.get(page);
            if (pending != null) {
                // The page is already open for this app (the activity was
                // relaunched and asked again): the one answer ends both.
                pending.add(w);
                return ActivityManager.START_SUCCESS;
            }
            mPages.put(page, new ArrayList<>(Collections.singletonList(w)));
        }
        BrokerCodec.Caller caller = new BrokerCodec.Caller(source.uid, own, source.pid);
        Thread t = new Thread(() -> ask(access, page, caller), "andruna-access-" + own);
        t.setDaemon(true);
        t.start();
        return ActivityManager.START_SUCCESS;
    }

    /** An activity waiting for the page of a special app access to close. */
    private static final class Waiter {
        final ActivityTaskManagerService.ActivityRecord source;
        final ActivityTaskManagerService.ActivityRecord result;
        final String resultWho;
        final int requestCode;

        Waiter(ActivityTaskManagerService.ActivityRecord source,
                ActivityTaskManagerService.ActivityRecord result, String resultWho,
                int requestCode) {
            this.source = source;
            this.result = result;
            this.resultWho = resultWho;
            this.requestCode = requestCode;
        }
    }

    /** The open pages, by permission and package: who waits for them. */
    private final java.util.Map<String, List<Waiter>> mPages = new java.util.HashMap<>();

    private void ask(Access access, String page, BrokerCodec.Caller caller) {
        boolean allowed = false;
        try {
            Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
            if (b == null) {
                throw new IOException("sysd's broker channel is not connected");
            }
            BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.PERM_REQUEST, caller);
            call.permissions = new ArrayList<>(Collections.singletonList(access.permission));
            BrokerCodec.Message reply = b.call(call, 0);
            if (reply.kind != BrokerCodec.PERM_RESULTS || reply.results == null
                    || reply.results.length != 1) {
                throw Broker.exception(reply);
            }
            allowed = reply.results[0];
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, access.permission + " of " + caller.packageName + " failed: "
                    + e.getMessage());
        }
        if (allowed) {
            // sysd announces the same over the control channel.
            mControl.addAllowedOp(caller.packageName, access.op);
        }
        Slog.i(TAG, access.permission + " for " + caller.packageName + ": "
                + (allowed ? "allowed" : "not allowed"));
        List<Waiter> waiters;
        synchronized (mPages) {
            waiters = mPages.remove(page);
        }
        for (Waiter w : waiters) {
            if (w.result != null && w.requestCode >= 0) {
                mAtm.deliverResult(w.result, w.resultWho, w.requestCode,
                        Activity.RESULT_CANCELED, null);
            }
            mAtm.release(w.source);
        }
    }

    /** The result intent for {@code names} and their results. */
    static Intent resultData(String[] names, boolean[] granted) {
        int[] results = new int[names.length];
        for (int i = 0; i < names.length; i++) {
            results[i] = granted != null && i < granted.length && granted[i]
                    ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
        }
        Intent data = new Intent(PackageManager.ACTION_REQUEST_PERMISSIONS);
        data.putExtra(PackageManager.EXTRA_REQUEST_PERMISSIONS_NAMES, names);
        data.putExtra(PackageManager.EXTRA_REQUEST_PERMISSIONS_RESULTS, results);
        return data;
    }

    /**
     * Starts a request for the activity {@code resultTo}; returns
     * {@code START_SUCCESS} at once (the dialog waits for the user on a
     * thread of its own) or an error code.
     */
    int start(String callingPackage, Intent intent, IBinder resultTo, String resultWho,
            int requestCode) {
        ActivityTaskManagerService.ActivityRecord r = resultTo != null ? mAtm.record(resultTo)
                : null;
        if (r == null || r.uid != Binder.getCallingUid()) {
            Slog.w(TAG, "permission request without a calling activity of uid "
                    + Binder.getCallingUid());
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        String[] names = intent.getStringArrayExtra(PackageManager.EXTRA_REQUEST_PERMISSIONS_NAMES);
        if (names == null) {
            names = new String[0];
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, callingPackage);
        String[] asked = names;
        Thread t = new Thread(() -> request(r, caller, asked, resultWho, requestCode),
                "andruna-permissions-" + caller.packageName);
        t.setDaemon(true);
        t.start();
        Slog.i(TAG, "requestPermissions " + Arrays.toString(names) + " for "
                + r.component.flattenToShortString() + " (request " + requestCode + ")");
        return ActivityManager.START_SUCCESS;
    }

    private void request(ActivityTaskManagerService.ActivityRecord r,
            BrokerCodec.Caller caller, String[] names, String resultWho, int requestCode) {
        boolean[] granted = new boolean[names.length];
        try {
            if (names.length > 0) {
                Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
                if (b == null) {
                    throw new IOException("sysd's broker channel is not connected");
                }
                BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.PERM_REQUEST, caller);
                call.permissions = new ArrayList<>(Arrays.asList(names));
                BrokerCodec.Message reply = b.call(call, 0);
                if (reply.kind != BrokerCodec.PERM_RESULTS || reply.results == null
                        || reply.results.length != names.length) {
                    throw Broker.exception(reply);
                }
                granted = reply.results;
            }
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "permission request of " + caller.packageName + " failed: "
                    + e.getMessage());
            for (int i = 0; i < names.length; i++) {
                granted[i] = Permissions.check(names[i], r.uid)
                        == PackageManager.PERMISSION_GRANTED;
            }
        }
        List<String> now = new ArrayList<>();
        for (int i = 0; i < names.length; i++) {
            if (granted[i]) {
                now.add(names[i]);
            }
        }
        // sysd announces the same over the control channel; until that
        // line arrives, checks already see the grants.
        mControl.addGranted(caller.packageName, now);
        Slog.i(TAG, "requestPermissions for " + caller.packageName + ": "
                + Arrays.toString(names) + " -> " + Arrays.toString(granted));
        if (requestCode >= 0) {
            mAtm.deliverResult(r, resultWho, requestCode, Activity.RESULT_OK,
                    resultData(names, granted));
        }
    }
}
