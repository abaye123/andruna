package org.andruna.server;

import android.credentials.ClearCredentialStateRequest;
import android.credentials.CreateCredentialRequest;
import android.credentials.CreateCredentialResponse;
import android.credentials.Credential;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialRequest;
import android.credentials.GetCredentialResponse;
import android.credentials.IClearCredentialStateCallback;
import android.credentials.ICreateCredentialCallback;
import android.credentials.ICredentialManager;
import android.credentials.IGetCredentialCallback;
import android.credentials.IPrepareGetCredentialCallback;
import android.credentials.PrepareGetCredentialResponseInternal;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ICancellationSignal;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import java.io.IOException;
import java.util.Set;
import java.util.concurrent.atomic.AtomicLong;

import org.andruna.server.gen.UnsupportedICredentialManager;

/**
 * {@code credential}: Credential Manager's passkeys on Windows' WebAuthn API
 * (ADR 0177).
 *
 * <ul>
 *   <li>executeCreateCredential, executeGetCredential with a passkey
 *       ({@code TYPE_PUBLIC_KEY_CREDENTIAL}): the request JSON goes to
 *       sysd (PASSKEY), which checks the relying party's asset links,
 *       writes the client data with the app's origin and shows Windows'
 *       dialog over the app's window; the WebAuthn response JSON, or the
 *       error, goes to the app's callback. The app's cancel cancels it
 *       (PASSKEY_CANCEL).
 *   <li>Other credential types: TYPE_NO_CREATE_OPTIONS and
 *       TYPE_NO_CREDENTIAL (no credential provider services).
 *   <li>A request with an origin of its own: refused (it needs
 *       CREDENTIAL_MANAGER_SET_ORIGIN, which no app holds).
 *   <li>executePrepareGetCredential: no credential is known before Windows'
 *       dialog asks for one. Without a passkey option the answer is that
 *       there is none; with one it is an error, after which an app makes
 *       the plain request.
 *   <li>clearCredentialState: succeeds (nothing is kept);
 *       isServiceEnabled: true.
 * </ul>
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class CredentialManagerService extends UnsupportedICredentialManager {
    public static final String NAME = "credential";
    private static final String TAG = "AndrunaCredential";

    private final Control mControl;
    private final Coverage mCoverage;
    private final AtomicLong mNextRequest = new AtomicLong(1);

    public CredentialManagerService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), ICredentialManager.Stub.class);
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

    /** sysd's answer: [error, json]; "Interrupted" when sysd cannot be asked. */
    private interface Answer {
        void deliver(String error, String json);
    }

    /**
     * Sends a passkey request to sysd on a thread of its own (Windows'
     * dialog waits for the user); the transport the app cancels it with.
     */
    private ICancellationSignal passkey(BrokerCodec.Caller caller, boolean create, String json,
            Answer answer) {
        long request = mNextRequest.getAndIncrement() & 0xFFFFFFFFL;
        ICancellationSignal transport = CancellationSignal.createTransport();
        CancellationSignal signal = CancellationSignal.fromTransport(transport);
        if (signal != null) {
            signal.setOnCancelListener(() -> cancel(caller, request));
        }
        Thread t = new Thread(() -> {
            String error = "Interrupted";
            String body = "";
            Broker b = Broker.get(5_000);
            if (b != null) {
                BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.PASSKEY, caller);
                m.request = request;
                m.flag = create;
                m.name = json;
                try {
                    BrokerCodec.Message r = b.call(m, 0);
                    if (r != null && r.kind == BrokerCodec.PASSKEY_REPLY) {
                        error = r.errorMessage;
                        body = r.name;
                    }
                } catch (IOException e) {
                    Slog.w(TAG, "passkey: " + e.getMessage());
                }
            }
            Slog.i(TAG, caller.packageName + ": passkey " + (create ? "create" : "get")
                    + (error.isEmpty() ? " succeeded" : " -> " + error));
            answer.deliver(error, body);
        }, "passkey-" + request);
        t.setDaemon(true);
        t.start();
        return transport;
    }

    private void cancel(BrokerCodec.Caller caller, long request) {
        Broker b = Broker.get(5_000);
        if (b == null) {
            return;
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.PASSKEY_CANCEL, caller);
        m.request = request;
        try {
            b.call(m, Broker.CALL_TIMEOUT_MS);
        } catch (IOException e) {
            Slog.w(TAG, "passkey cancel: " + e.getMessage());
        }
    }

    @Override
    public ICancellationSignal executeCreateCredential(CreateCredentialRequest request,
            ICreateCredentialCallback callback, String callingPackage) {
        BrokerCodec.Caller caller = Broker.caller(mControl, callingPackage);
        if (!PasskeyRules.isPasskey(request.getType())) {
            createError(callback, PasskeyRules.CREATE_NO_OPTIONS,
                    "No credential provider for " + request.getType());
            return null;
        }
        if (request.getOrigin() != null) {
            createError(callback, PasskeyRules.errorType(true, "NotAllowedError"),
                    "Setting the origin needs CREDENTIAL_MANAGER_SET_ORIGIN");
            return null;
        }
        String json = request.getCredentialData().getString(PasskeyRules.KEY_REQUEST_JSON);
        if (json == null) {
            createError(callback, PasskeyRules.errorType(true, "DataError"),
                    "No request JSON");
            return null;
        }
        return passkey(caller, true, json, (error, body) -> {
            if (!error.isEmpty()) {
                createError(callback, PasskeyRules.errorType(true, error),
                        PasskeyRules.errorMessage(error));
                return;
            }
            Bundle data = new Bundle();
            data.putString(PasskeyRules.KEY_REGISTRATION_JSON, body);
            try {
                callback.onResponse(new CreateCredentialResponse(data));
            } catch (RemoteException e) {
                Slog.w(TAG, "the app is gone: " + e.getMessage());
            }
        });
    }

    @Override
    public ICancellationSignal executeGetCredential(GetCredentialRequest request,
            IGetCredentialCallback callback, String callingPackage) {
        BrokerCodec.Caller caller = Broker.caller(mControl, callingPackage);
        if (request.getOrigin() != null) {
            getError(callback, PasskeyRules.errorType(false, "NotAllowedError"),
                    "Setting the origin needs CREDENTIAL_MANAGER_SET_ORIGIN");
            return null;
        }
        CredentialOption option = passkeyOption(request);
        String json = option == null ? null
                : option.getCredentialRetrievalData().getString(PasskeyRules.KEY_REQUEST_JSON);
        if (json == null) {
            getError(callback, PasskeyRules.GET_NO_CREDENTIAL,
                    "No credential provider for these options");
            return null;
        }
        return passkey(caller, false, json, (error, body) -> {
            if (!error.isEmpty()) {
                getError(callback, PasskeyRules.errorType(false, error),
                        PasskeyRules.errorMessage(error));
                return;
            }
            Bundle data = new Bundle();
            data.putString(PasskeyRules.KEY_AUTHENTICATION_JSON, body);
            try {
                callback.onResponse(new GetCredentialResponse(
                        new Credential(PasskeyRules.TYPE_PUBLIC_KEY, data)));
            } catch (RemoteException e) {
                Slog.w(TAG, "the app is gone: " + e.getMessage());
            }
        });
    }

    /** The first passkey option of a request, or null. */
    private static CredentialOption passkeyOption(GetCredentialRequest request) {
        for (CredentialOption o : request.getCredentialOptions()) {
            if (PasskeyRules.isPasskey(o.getType())) {
                return o;
            }
        }
        return null;
    }

    @Override
    public ICancellationSignal executePrepareGetCredential(GetCredentialRequest request,
            IPrepareGetCredentialCallback prepared, IGetCredentialCallback callback,
            String callingPackage) {
        Broker.caller(mControl, callingPackage);
        try {
            if (passkeyOption(request) != null) {
                prepared.onError(PasskeyRules.errorType(false, "NotSupportedError"),
                        "Passkeys are not listed before they are asked for");
            } else {
                prepared.onResponse(new PrepareGetCredentialResponseInternal(false, Set.of(),
                        false, false, null));
            }
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
        return null;
    }

    @Override
    public ICancellationSignal clearCredentialState(ClearCredentialStateRequest request,
            IClearCredentialStateCallback callback, String callingPackage) {
        Broker.caller(mControl, callingPackage);
        try {
            callback.onSuccess();
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
        return null;
    }

    @Override
    public boolean isServiceEnabled() {
        return true;
    }

    private static void createError(ICreateCredentialCallback callback, String type,
            String message) {
        try {
            callback.onError(type, message);
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
    }

    private static void getError(IGetCredentialCallback callback, String type, String message) {
        try {
            callback.onError(type, message);
        } catch (RemoteException e) {
            Slog.w(TAG, "the app is gone: " + e.getMessage());
        }
    }
}
