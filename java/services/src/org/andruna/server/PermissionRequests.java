package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ResultInfo;
import android.app.AppOpsManager;
import android.app.servertransaction.ActivityResultItem;
import android.app.servertransaction.ClientTransaction;
import android.app.servertransaction.PauseActivityItem;
import android.app.servertransaction.ResumeActivityItem;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.os.RemoteException;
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
 * calling activity ({@code ActivityResultItem}), which takes them through
 * onPause, onRequestPermissionsResult and onResume as when the permission
 * controller's activity finishes on Android. There is no permission
 * controller process.
 *
 * <p>The result is {@code RESULT_OK} with the permission names and a grant
 * result for each; when sysd cannot be reached every permission the app
 * does not hold already is denied.
 *
 * <p>All files access (ADR 0146): an app opens Settings'
 * {@code ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION} (for its own
 * package) or {@code ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION}. Andruna has
 * no Settings app; the system server pauses the app's activity as the
 * settings page would, asks sysd ({@code PERM_REQUEST} with
 * {@code MANAGE_EXTERNAL_STORAGE}), which shows its dialog when the app
 * requests the permission and the user has not allowed it yet and keeps
 * the answer, and then resumes the activity. The activity's result is
 * {@code RESULT_CANCELED} with no data, as the settings page sets none;
 * the app reads the answer from {@code Environment.isExternalStorageManager}.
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

    /** Whether {@code intent} opens all files access settings (ADR 0146). */
    static boolean matchesAllFiles(Intent intent) {
        String a = intent != null ? intent.getAction() : null;
        return Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION.equals(a)
                || Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION.equals(a);
    }

    /**
     * Opens all files access for the app of {@code source}, the activity
     * the start comes from; {@code result} is the activity that gets the
     * result ({@code requestCode} at least 0), or null. Another package's
     * page is not opened ({@code START_INTENT_NOT_RESOLVED}).
     */
    int startAllFiles(String callingPackage, Intent intent,
            ActivityTaskManagerService.ActivityRecord source,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        if (source == null) {
            Slog.w(TAG, "all files access without a calling activity of uid "
                    + Binder.getCallingUid());
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        String own = source.component.getPackageName();
        Uri data = intent.getData();
        if (Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION.equals(intent.getAction())
                && data != null && !own.equals(data.getSchemeSpecificPart())) {
            Missing.count(source.uid, ActivityTaskManagerService.NAME
                    + ".startActivity.allFilesAccess.otherPackage");
            Slog.w(TAG, "all files access settings of " + data + " from " + own
                    + ": not started");
            return ActivityManager.START_INTENT_NOT_RESOLVED;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            ClientTransaction pause = new ClientTransaction(source.app);
            pause.addTransactionItem(new PauseActivityItem(source.token, false /* finished */,
                    true /* userLeaving */, false /* dontReport */, false /* autoEnteringPip */));
            source.app.scheduleTransaction(pause);
        } catch (RemoteException e) {
            return ActivityManager.START_CANCELED;
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        Waiter w = new Waiter(source, result, resultWho, requestCode);
        Slog.i(TAG, "all files access for " + source.component.flattenToShortString()
                + " (request " + requestCode + ")");
        synchronized (mAllFiles) {
            List<Waiter> pending = mAllFiles.get(own);
            if (pending != null) {
                // The page is already open for this app (the activity was
                // relaunched and asked again): the one answer ends both.
                pending.add(w);
                return ActivityManager.START_SUCCESS;
            }
            mAllFiles.put(own, new ArrayList<>(Collections.singletonList(w)));
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, own);
        Thread t = new Thread(() -> allFiles(caller), "andruna-all-files-" + own);
        t.setDaemon(true);
        t.start();
        return ActivityManager.START_SUCCESS;
    }

    /** An activity waiting for the all files access page to close. */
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

    /** The open all files access pages, by package: who waits for them. */
    private final java.util.Map<String, List<Waiter>> mAllFiles = new java.util.HashMap<>();

    private void allFiles(BrokerCodec.Caller caller) {
        String permission = android.Manifest.permission.MANAGE_EXTERNAL_STORAGE;
        boolean allowed = false;
        try {
            Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
            if (b == null) {
                throw new IOException("sysd's broker channel is not connected");
            }
            BrokerCodec.Message call = BrokerCodec.call(BrokerCodec.PERM_REQUEST, caller);
            call.permissions = new ArrayList<>(Collections.singletonList(permission));
            BrokerCodec.Message reply = b.call(call, 0);
            if (reply.kind != BrokerCodec.PERM_RESULTS || reply.results == null
                    || reply.results.length != 1) {
                throw Broker.exception(reply);
            }
            allowed = reply.results[0];
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "all files access of " + caller.packageName + " failed: "
                    + e.getMessage());
        }
        if (allowed) {
            // sysd announces the same over the control channel.
            mControl.addAllowedOp(caller.packageName,
                    AppOpsManager.OPSTR_MANAGE_EXTERNAL_STORAGE);
        }
        Slog.i(TAG, "all files access for " + caller.packageName + ": "
                + (allowed ? "allowed" : "not allowed"));
        List<Waiter> waiters;
        synchronized (mAllFiles) {
            waiters = mAllFiles.remove(caller.packageName);
        }
        // Each activity once: its results, then it resumes.
        List<IBinder> resumed = new ArrayList<>();
        for (Waiter w : waiters) {
            if (resumed.contains(w.source.token) || mAtm.record(w.source.token) == null) {
                continue;
            }
            resumed.add(w.source.token);
            try {
                ClientTransaction t = new ClientTransaction(w.source.app);
                for (Waiter r : waiters) {
                    if (r.result != null && r.requestCode >= 0
                            && r.result.token == w.source.token) {
                        t.addTransactionItem(new ActivityResultItem(r.result.token,
                                Collections.singletonList(new ResultInfo(r.resultWho,
                                        r.requestCode, Activity.RESULT_CANCELED, null))));
                    }
                }
                t.addTransactionItem(new ResumeActivityItem(w.source.token,
                        false /* isForward */, false /* shouldSendCompatFakeFocus */));
                w.source.life.send(() -> w.source.app.scheduleTransaction(t));
            } catch (RemoteException e) {
                Slog.w(TAG, "the activity is gone: " + e.getMessage());
            }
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
        if (requestCode < 0 || mAtm.record(r.token) == null) {
            return;
        }
        try {
            ClientTransaction t = new ClientTransaction(r.app);
            t.addTransactionItem(new ActivityResultItem(r.token, Collections.singletonList(
                    new ResultInfo(resultWho, requestCode, Activity.RESULT_OK,
                            resultData(names, granted)))));
            r.life.send(() -> r.app.scheduleTransaction(t));
        } catch (RemoteException e) {
            Slog.w(TAG, "the activity is gone: " + e.getMessage());
        }
    }
}
