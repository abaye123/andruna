package org.andruna.server;

import android.accounts.AccountManager;
import android.accounts.IAccountAuthenticator;
import android.accounts.IAccountAuthenticatorResponse;
import android.accounts.IAccountManagerResponse;
import android.app.IBinderSession;
import android.app.IServiceConnection;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ResolveInfo;
import android.content.pm.SigningDetails;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import java.util.List;
import java.util.NoSuchElementException;

/**
 * One request to an app's authenticator (ADR 0245): binds its service, asks
 * it, and gives the caller its answer once. It ends with an error when the
 * service cannot be bound, its process dies, or it says nothing for
 * {@link #TIMEOUT_MS}; and in silence when the caller is gone.
 *
 * <p>An answer counts from the authenticator's own app, or one with its
 * certificate, only: a caller that was given an intent holds this binder too.
 */
final class AccountSession extends IAccountAuthenticatorResponse.Stub {
    private static final String TAG = "AndrunaAccounts";
    /** As long as Android gives an authenticator. */
    private static final long TIMEOUT_MS = 15 * 60_000;
    /** Until its service is bound; its process may have to start. */
    private static final long BIND_TIMEOUT_MS = 90_000;
    private static final int GRANT_FLAGS = Intent.FLAG_GRANT_READ_URI_PERMISSION
            | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
            | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
            | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION;

    /** What a session needs of the system server. */
    static final class Env {
        final Control control;
        final Packages packages;
        final Services services;
        final Handler handler;

        Env(Control control, Packages packages, Services services, Handler handler) {
            this.control = control;
            this.packages = packages;
            this.services = services;
            this.handler = handler;
        }
    }

    /** Binds an app's service for the system. */
    interface Services {
        boolean bind(ComponentName service, String action, IServiceConnection conn);

        void unbind(IServiceConnection conn);
    }

    /** Asks the authenticator. */
    interface Question {
        void ask(IAccountAuthenticator authenticator, IAccountAuthenticatorResponse response)
                throws RemoteException;
    }

    /** Who gets the answer. */
    interface Client {
        void onResult(Bundle result);

        void onError(int code, String message);

        /** Its binder, whose death ends the session; or null. */
        IBinder binder();
    }

    /**
     * What becomes of an answer without an intent before the client gets
     * it. A {@link SecurityException} or null is an invalid answer.
     */
    interface Answer {
        Bundle of(Bundle result);
    }

    private final Env mEnv;
    private final AccountWire.Session mTo;
    private final boolean mActivity;
    private final Question mQuestion;
    private final Answer mAnswer;
    private final Runnable mTimeout = () -> onEnd("timeout");
    private final Runnable mBindTimeout = () -> onEnd("the authenticator's service is not bound");
    private final IBinder.DeathRecipient mClientDeath = this::close;
    private final IBinder.DeathRecipient mAuthenticatorDeath = () -> onEnd("disconnected");
    private Client mClient;
    private IBinder mAuthenticator;
    private boolean mClosed;

    private final IServiceConnection mConnection = new IServiceConnection.Stub() {
        @Override
        public void connected(ComponentName name, IBinder service, IBinderSession session,
                boolean dead) {
            onConnected(dead ? null : service);
        }
    };

    private AccountSession(Env env, AccountWire.Session to, boolean activity, Client client,
            Question question, Answer answer) {
        mEnv = env;
        mTo = to;
        mActivity = activity;
        mClient = client;
        mQuestion = question;
        mAnswer = answer;
    }

    /**
     * Asks the authenticator {@code to}. {@code activity}: the caller starts
     * an intent it gets and waits for the answer after it.
     */
    static void start(Env env, AccountWire.Session to, boolean activity, Client client,
            Question question, Answer answer) {
        new AccountSession(env, to, activity, client, question, answer).start();
    }

    private void start() {
        IBinder client = mClient.binder();
        if (client != null) {
            try {
                client.linkToDeath(mClientDeath, 0);
            } catch (RemoteException e) {
                close();
                return;
            }
        }
        mEnv.handler.postDelayed(mTimeout, TIMEOUT_MS);
        mEnv.handler.postDelayed(mBindTimeout, BIND_TIMEOUT_MS);
        long ident = Binder.clearCallingIdentity();
        try {
            if (!mEnv.services.bind(new ComponentName(mTo.packageName, mTo.service),
                    AccountManager.ACTION_AUTHENTICATOR_INTENT, mConnection)) {
                onEnd("bind failure");
            }
            boolean closed;
            synchronized (this) {
                closed = mClosed;
            }
            if (closed) {
                // Closed before there was a binding to undo.
                mEnv.services.unbind(mConnection);
            }
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    private void onConnected(IBinder service) {
        if (service == null) {
            onEnd("disconnected");
            return;
        }
        synchronized (this) {
            // The service is asked once, also when it is bound again.
            if (mClosed || mAuthenticator != null) {
                return;
            }
            mAuthenticator = service;
        }
        mEnv.handler.removeCallbacks(mBindTimeout);
        try {
            service.linkToDeath(mAuthenticatorDeath, 0);
            mQuestion.ask(IAccountAuthenticator.Stub.asInterface(service), this);
        } catch (RemoteException | RuntimeException e) {
            onEnd("remote exception");
        }
    }

    private void onEnd(String why) {
        fail(AccountManager.ERROR_CODE_REMOTE_EXCEPTION, why);
    }

    private void fail(int code, String message) {
        Client c = close();
        if (c != null) {
            Slog.w(TAG, "the authenticator of " + mTo.packageName + ": error " + code);
            c.onError(code, message);
        }
    }

    /** Also for one whose process was gone before it could be linked. */
    static void unlink(IBinder binder, IBinder.DeathRecipient death) {
        try {
            binder.unlinkToDeath(death, 0);
        } catch (NoSuchElementException e) {
            // Never linked.
        }
    }

    /** Ends the session; the client that has no answer yet, or null. */
    private Client close() {
        Client c;
        IBinder authenticator;
        synchronized (this) {
            if (mClosed) {
                return null;
            }
            mClosed = true;
            c = mClient;
            mClient = null;
            authenticator = mAuthenticator;
        }
        mEnv.handler.removeCallbacks(mTimeout);
        mEnv.handler.removeCallbacks(mBindTimeout);
        if (c != null && c.binder() != null) {
            unlink(c.binder(), mClientDeath);
        }
        if (authenticator != null) {
            unlink(authenticator, mAuthenticatorDeath);
        }
        long ident = Binder.clearCallingIdentity();
        try {
            mEnv.services.unbind(mConnection);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        return c;
    }

    /** Whether the caller may answer for the authenticator. */
    private boolean answers() {
        int uid = Binder.getCallingUid();
        if (uid == mTo.uid || uid == Process.SYSTEM_UID) {
            return true;
        }
        for (Control.Pkg p : mEnv.control.packagesForUid(uid)) {
            if (sharesAccounts(p.name)) {
                return true;
            }
        }
        Slog.w(TAG, "uid " + uid + " is not the authenticator of " + mTo.packageName);
        return false;
    }

    /** As {@code PackageManagerInternal.hasSignatureCapability} with AUTH. */
    private boolean sharesAccounts(String packageName) {
        SigningDetails theirs = mEnv.packages.signingDetails(packageName);
        SigningDetails own = mEnv.packages.signingDetails(mTo.packageName);
        return theirs != SigningDetails.UNKNOWN && own != SigningDetails.UNKNOWN
                && (theirs.checkCapability(own, SigningDetails.CertCapabilities.AUTH)
                        || own.hasAncestorOrSelf(theirs));
    }

    @Override
    public void onResult(Bundle result) {
        if (!answers()) {
            return;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            answer(result);
        } catch (RuntimeException e) {
            // What an app wrote in the bundle cannot be read, or sysd refused.
            Slog.w(TAG, "an answer of " + mTo.packageName + ": " + e.getClass().getSimpleName());
            fail(AccountManager.ERROR_CODE_INVALID_RESPONSE, "invalid answer");
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    private void answer(Bundle result) {
        if (result == null) {
            fail(AccountManager.ERROR_CODE_INVALID_RESPONSE, "null bundle returned");
            return;
        }
        Intent intent = result.getParcelable(AccountManager.KEY_INTENT, Intent.class);
        if (intent != null) {
            // Nothing but the intent, written by this process: what the app
            // wrote is not read a second time.
            Intent checked = checked(intent);
            if (checked == null) {
                fail(AccountManager.ERROR_CODE_INVALID_RESPONSE,
                        "invalid intent in bundle returned");
                return;
            }
            Bundle b = new Bundle();
            b.putParcelable(AccountManager.KEY_INTENT, checked);
            for (String k : new String[] {AccountManager.KEY_AUTH_FAILED_MESSAGE,
                    AccountManager.KEY_ACCOUNT_NAME, AccountManager.KEY_ACCOUNT_TYPE}) {
                if (result.getString(k) != null) {
                    b.putString(k, result.getString(k));
                }
            }
            give(b, mActivity);
            return;
        }
        int code = result.getInt(AccountManager.KEY_ERROR_CODE, -1);
        if (code > 0) {
            fail(code, result.getString(AccountManager.KEY_ERROR_MESSAGE));
            return;
        }
        synchronized (this) {
            if (mClosed) {
                return;
            }
        }
        Bundle b = mAnswer.of(result);
        if (b == null) {
            fail(AccountManager.ERROR_CODE_INVALID_RESPONSE, "no result in response");
            return;
        }
        give(b, false);
    }

    private void give(Bundle b, boolean more) {
        Client c;
        if (more) {
            synchronized (this) {
                c = mClient;
            }
        } else {
            c = close();
        }
        if (c != null) {
            c.onResult(b);
        }
    }

    /**
     * The intent the user's app may start for the authenticator: to an
     * activity of an app that shares its certificate, with no access to
     * any content; null for another one.
     */
    private Intent checked(Intent asked) {
        // As it is after this process wrote it.
        Parcel p = Parcel.obtain();
        Intent intent;
        try {
            asked.writeToParcel(p, 0);
            p.setDataPosition(0);
            intent = Intent.CREATOR.createFromParcel(p);
        } finally {
            p.recycle();
        }
        if ("content".equals(intent.getScheme()) || (intent.getFlags() & GRANT_FLAGS) != 0
                || intent.getSelector() != null) {
            return null;
        }
        if (intent.getClipData() == null) {
            intent.setClipData(ClipData.newPlainText(null, null));
        }
        List<ResolveInfo> found = mEnv.packages.query(intent, intent.getType(), 0, false, true);
        if (found.isEmpty()) {
            return null;
        }
        ComponentName cn = found.get(0).getComponentInfo().getComponentName();
        if (!cn.getPackageName().equals(mTo.packageName) && !sharesAccounts(cn.getPackageName())) {
            Slog.w(TAG, "the intent of " + mTo.packageName + " is to " + cn.getPackageName());
            return null;
        }
        return intent.setComponent(cn);
    }

    @Override
    public void onRequestContinued() {
        // The answer comes later; the timeout stays.
    }

    @Override
    public void onError(int errorCode, String errorMessage) {
        if (answers()) {
            fail(errorCode, errorMessage);
        }
    }

    /** The caller of {@code IAccountManager}. */
    static Client client(IAccountManagerResponse r) {
        return new Client() {
            @Override
            public void onResult(Bundle result) {
                try {
                    r.onResult(result);
                } catch (RemoteException | RuntimeException e) {
                    // The app is gone, or gave a binder that is no response.
                }
            }

            @Override
            public void onError(int code, String message) {
                try {
                    r.onError(code, message);
                } catch (RemoteException | RuntimeException e) {
                    // As above.
                }
            }

            @Override
            public IBinder binder() {
                return r.asBinder();
            }
        };
    }
}
