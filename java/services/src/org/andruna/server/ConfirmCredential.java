package org.andruna.server;

import android.app.ActivityManager;
import android.app.ResultInfo;
import android.app.servertransaction.ActivityResultItem;
import android.app.servertransaction.ClientTransaction;
import android.app.servertransaction.PauseActivityItem;
import android.app.servertransaction.ResumeActivityItem;
import android.content.Intent;
import android.os.Binder;
import android.os.RemoteException;
import android.util.Slog;

import java.util.Collections;
import java.util.concurrent.atomic.AtomicLong;

/**
 * KeyguardManager's confirmation of the device credential on Windows Hello
 * (ADR 0169): an app starts the intent of
 * {@code createConfirmDeviceCredentialIntent} for a result, typically to
 * unlock keys with an authentication timeout. Andruna has no Settings app
 * and no lock screen; the system server pauses the app's activity as the
 * confirmation screen would, shows Windows Hello's dialog over the app's
 * window with the intent's title and description, and returns
 * {@code RESULT_OK} when Windows verified the user (sysd then records the
 * verification in the keystore) or {@code RESULT_CANCELED} otherwise, and
 * resumes the activity.
 */
final class ConfirmCredential {
    private static final String TAG = "AndrunaConfirmCredential";
    /** Request ids of these verifications, apart from the auth service's. */
    private static final AtomicLong NEXT_REQUEST = new AtomicLong(0x8000_0000L);

    private final Control mControl;
    private final ActivityTaskManagerService mAtm;
    private final WindowsHello mHello;

    ConfirmCredential(Control control, ActivityTaskManagerService atm, WindowsHello hello) {
        mControl = control;
        mAtm = atm;
        mHello = hello;
    }

    /** Whether {@code intent} confirms the device credential. */
    static boolean matches(Intent intent) {
        return intent != null && BiometricRules.confirmsCredential(intent.getAction());
    }

    /**
     * Confirms the credential for the app of {@code source}, the activity
     * the start comes from; {@code result} gets the result
     * ({@code requestCode} at least 0), or null.
     */
    int start(Intent intent, ActivityTaskManagerService.ActivityRecord source,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        if (source == null) {
            Slog.w(TAG, "credential confirmation without a calling activity of uid "
                    + Binder.getCallingUid());
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        String message = BiometricRules.dialogText(
                intent.getCharSequenceExtra(BiometricRules.EXTRA_TITLE),
                intent.getCharSequenceExtra(BiometricRules.EXTRA_DESCRIPTION));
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
        String pkg = source.component.getPackageName();
        BrokerCodec.Caller caller = Broker.caller(mControl, pkg);
        Thread t = new Thread(() -> confirm(caller, message, source, result, resultWho,
                requestCode), "andruna-confirm-credential-" + pkg);
        t.setDaemon(true);
        t.start();
        Slog.i(TAG, "credential confirmation for " + source.component.flattenToShortString()
                + " (request " + requestCode + ")");
        return ActivityManager.START_SUCCESS;
    }

    private void confirm(BrokerCodec.Caller caller, String message,
            ActivityTaskManagerService.ActivityRecord source,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        int outcome = mHello.secure()
                ? mHello.verify(caller, NEXT_REQUEST.getAndIncrement() & 0xFFFFFFFFL, message, 0)
                : BrokerCodec.HELLO_NOT_CONFIGURED;
        int code = BiometricRules.confirmCredentialResult(outcome);
        Slog.i(TAG, caller.packageName + ": Windows Hello " + outcome + " -> result " + code);
        if (mAtm.record(source.token) == null) {
            return;
        }
        try {
            ClientTransaction t = new ClientTransaction(source.app);
            if (result != null && requestCode >= 0 && result.token == source.token) {
                t.addTransactionItem(new ActivityResultItem(result.token,
                        Collections.singletonList(new ResultInfo(resultWho, requestCode, code,
                                null))));
            }
            t.addTransactionItem(new ResumeActivityItem(source.token, false /* isForward */,
                    false /* shouldSendCompatFakeFocus */));
            source.life.send(() -> source.app.scheduleTransaction(t));
        } catch (RemoteException e) {
            Slog.w(TAG, "the activity is gone: " + e.getMessage());
        }
    }
}
