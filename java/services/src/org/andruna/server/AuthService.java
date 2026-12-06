package org.andruna.server;

import android.hardware.biometrics.IAuthService;
import android.hardware.biometrics.IBiometricServiceReceiver;
import android.hardware.biometrics.PromptInfo;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;

import org.andruna.server.gen.UnsupportedIAuthService;

/**
 * {@code auth}: BiometricManager and BiometricPrompt on Windows Hello
 * (ADR 0169).
 *
 * <ul>
 *   <li>canAuthenticate, hasEnrolledBiometrics: Windows Hello's state on
 *       this PC ({@link BiometricRules}): its face and fingerprint as
 *       BIOMETRIC_WEAK, its PIN as the device credential, never
 *       BIOMETRIC_STRONG
 *   <li>authenticate: Windows Hello's own dialog, owned by the app's
 *       window; its result is the app's (success, the user's cancel,
 *       lockout...). A crypto prompt's operation is authorized in the
 *       keystore by sysd after a verification for its challenge
 *   <li>cancelAuthentication: closes the dialog; the app gets
 *       BIOMETRIC_ERROR_CANCELED
 *   <li>getAuthenticatorIds: none (no strong biometric, so keys bound to
 *       a biometric alone cannot be made, as on a device without one)
 *   <li>getLastAuthenticationTime: the last verification of this system
 *       server, for the device credential
 * </ul>
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class AuthService extends UnsupportedIAuthService {
    public static final String NAME = "auth";
    private static final String TAG = "AndrunaAuth";
    /** BiometricAuthenticator.TYPE_NONE: the modality of errors. */
    private static final int MODALITY_NONE = 0;
    /** BiometricManager.BIOMETRIC_NO_AUTHENTICATION. */
    private static final long NO_AUTHENTICATION = -1;

    private final Control mControl;
    private final WindowsHello mHello;
    private final Coverage mCoverage;
    private final AtomicLong mNextRequest = new AtomicLong(1);
    private final Map<Long, Request> mRequests = new ConcurrentHashMap<>();

    private static final class Request {
        final BrokerCodec.Caller caller;
        volatile boolean canceled;

        Request(BrokerCodec.Caller caller) {
            this.caller = caller;
        }
    }

    public AuthService(Control control, WindowsHello hello) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mHello = hello;
        mCoverage = new Coverage(NAME, getClass(), IAuthService.Stub.class);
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
    public int canAuthenticate(String opPackageName, int userId, int authenticators,
            int displayId) {
        return BiometricRules.canAuthenticate(authenticators, mHello.rulesState());
    }

    @Override
    public boolean hasEnrolledBiometrics(int userId, String opPackageName) {
        BiometricRules.State s = mHello.rulesState();
        return BiometricRules.credentialAvailable(s) && (s.enrolled & s.sensors) != 0;
    }

    @Override
    public long[] getAuthenticatorIds(int userId) {
        return new long[0];
    }

    @Override
    public long getLastAuthenticationTime(int userId, int authenticators) {
        if ((authenticators & BiometricRules.DEVICE_CREDENTIAL) == 0) {
            return NO_AUTHENTICATION;
        }
        return mHello.lastVerified();
    }

    @Override
    public long authenticate(IBinder token, long sessionId, int userId,
            IBiometricServiceReceiver receiver, String opPackageName, PromptInfo promptInfo) {
        BrokerCodec.Caller caller = Broker.caller(mControl, opPackageName);
        int authenticators = BiometricRules.effectiveAuthenticators(
                promptInfo.getAuthenticators(), promptInfo.isDeviceCredentialAllowed());
        long id = mNextRequest.getAndIncrement();
        int can = BiometricRules.canAuthenticate(authenticators, mHello.rulesState());
        if (can != BiometricRules.SUCCESS) {
            error(receiver, BiometricRules.promptErrorFor(can, authenticators));
            return id;
        }
        String message = message(promptInfo);
        Request req = new Request(caller);
        mRequests.put(id, req);
        Thread t = new Thread(() -> {
            int outcome;
            try {
                outcome = mHello.verify(caller, id & 0xFFFFFFFFL, message, sessionId);
            } finally {
                mRequests.remove(id);
            }
            int err = BiometricRules.promptError(outcome, authenticators, req.canceled);
            Slog.i(TAG, caller.packageName + ": Windows Hello " + outcome + " -> "
                    + (err == 0 ? "succeeded" : "error " + err));
            try {
                if (err == 0) {
                    receiver.onAuthenticationSucceeded(BiometricRules.resultType(authenticators));
                } else {
                    receiver.onError(MODALITY_NONE, err, 0);
                }
            } catch (RemoteException e) {
                Slog.w(TAG, "the app is gone: " + e.getMessage());
            }
        }, "hello-" + id);
        t.setDaemon(true);
        t.start();
        return id;
    }

    @Override
    public void cancelAuthentication(IBinder token, String opPackageName, long requestId) {
        Request req = mRequests.get(requestId);
        if (req == null) {
            return;
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, opPackageName);
        if (!caller.packageName.equals(req.caller.packageName)) {
            return;
        }
        req.canceled = true;
        mHello.cancel(req.caller, requestId & 0xFFFFFFFFL);
    }

    /** The text of Windows Hello's dialog: the prompt's title and description. */
    static String message(PromptInfo p) {
        return BiometricRules.dialogText(p.getTitle(), p.getSubtitle(), p.getDescription());
    }

    private static void error(IBiometricServiceReceiver receiver, int error) {
        try {
            receiver.onError(MODALITY_NONE, error, 0);
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
    }
}
