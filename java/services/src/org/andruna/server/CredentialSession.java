package org.andruna.server;

import android.app.ActivityManager;
import android.content.Intent;
import android.content.res.Resources;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialResponse;
import android.credentials.IGetCredentialCallback;
import android.os.IBinder;
import android.os.RemoteException;
import android.service.credentials.CallingAppInfo;
import android.service.credentials.CredentialProviderService;
import android.service.credentials.GetCredentialRequest;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * One app's request that credential providers can answer (ADR 0282): asks
 * them, lets the user choose when there is more than one way, opens the
 * provider's screen on the app's activity and gives the app what that
 * returns, once. The app's cancel or death ends it in silence.
 *
 * <p>Neither a token nor an account's name is logged.
 */
final class CredentialSession {
    private static final String TAG = "AndrunaCredential";
    /** The passkey in the chooser (sysd's chooser::PASSKEY). */
    private static final String PASSKEY = "org.andruna.credentials.Passkey";
    /** The requests of an app that wait, each with a thread. */
    private static final int MAX_WAITING = 8;
    private static final Map<Integer, Integer> sWaiting = new HashMap<>();
    /** Reads what the providers' screens return, not under the activities' lock. */
    private static final ExecutorService sResults = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "credential-results");
        t.setDaemon(true);
        return t;
    });

    /** Windows' passkey dialog for this request. */
    interface Passkey {
        /** Shows it; the number to cancel it with. */
        long ask(CredentialManagerService.Answer answer);

        void cancel(long request);

        /** What the app gets for its answer. */
        void deliver(IGetCredentialCallback callback, String error, String json);
    }

    private final BrokerCodec.Caller mCaller;
    private final ActivityTaskManagerService mAtm;
    private final CredentialProviders mProviders;
    private final List<CredentialProviders.Provider> mAsk;
    private final List<CredentialOption> mOptions;
    private final CallingAppInfo mApp;
    private final Passkey mPasskey;
    private final IBinder.DeathRecipient mDeath = this::cancel;
    private final IBinder mBinder;
    /** Null once the app has its answer or wants none. */
    private IGetCredentialCallback mCallback;
    /** The thread while it waits for providers. */
    private Thread mAsking;
    private ActivityTaskManagerService.ActivityRecord mScreen;
    private long mPasskeyRequest = -1;
    /** The provider's screen was opened: its result counts. */
    private boolean mOpened;
    /** A result that came before {@link #mOpened}. */
    private Runnable mEarly;

    /** {@code passkey}: null when the request has none. */
    CredentialSession(BrokerCodec.Caller caller, ActivityTaskManagerService atm,
            CredentialProviders providers, List<CredentialProviders.Provider> ask,
            List<CredentialOption> options, CallingAppInfo app, Passkey passkey,
            IGetCredentialCallback callback) {
        mCaller = caller;
        mAtm = atm;
        mProviders = providers;
        mAsk = ask;
        mOptions = options;
        mApp = app;
        mPasskey = passkey;
        mCallback = callback;
        mBinder = callback.asBinder();
    }

    void start() {
        if (!mAtm.userSees(mCaller.uid)) {
            error(PasskeyRules.GET_INTERRUPTED, "The app is not visible");
            return;
        }
        synchronized (sWaiting) {
            int n = sWaiting.getOrDefault(mCaller.uid, 0);
            if (n < MAX_WAITING) {
                sWaiting.put(mCaller.uid, n + 1);
            } else {
                n = -1;
            }
            if (n < 0) {
                error(PasskeyRules.GET_INTERRUPTED, "Too many requests at once");
                return;
            }
        }
        try {
            mBinder.linkToDeath(mDeath, 0);
        } catch (RemoteException e) {
            take();
        }
        Thread t = new Thread(() -> {
            try {
                run();
            } catch (RuntimeException e) {
                Slog.w(TAG, "request of " + mCaller.packageName, e);
                error(GetCredentialException.TYPE_UNKNOWN, "The request failed");
            } finally {
                synchronized (sWaiting) {
                    sWaiting.computeIfPresent(mCaller.uid, (u, n) -> n > 1 ? n - 1 : null);
                }
            }
        }, "credential-" + mCaller.packageName);
        t.setDaemon(true);
        t.start();
    }

    /** The app wants no answer any more, or is gone. */
    void cancel() {
        ActivityTaskManagerService.ActivityRecord screen;
        long passkey;
        synchronized (this) {
            if (take() == null) {
                return;
            }
            screen = mScreen;
            passkey = mPasskeyRequest;
            if (mAsking != null) {
                mAsking.interrupt();
            }
        }
        Slog.i(TAG, mCaller.packageName + ": the request is canceled by the app");
        if (screen != null) {
            mAtm.finishFor(screen);
        }
        if (passkey >= 0) {
            mPasskey.cancel(passkey);
        }
    }

    /** Ends the session; who gets the answer, or null when it had ended. */
    private synchronized IGetCredentialCallback take() {
        IGetCredentialCallback c = mCallback;
        mCallback = null;
        if (c != null) {
            AccountSession.unlink(mBinder, mDeath);
        }
        return c;
    }

    private void error(String type, String message) {
        IGetCredentialCallback c = take();
        if (c != null) {
            Slog.i(TAG, mCaller.packageName + ": no credential from a provider: " + message);
            CredentialManagerService.getError(c, type, message);
        }
    }

    private void run() {
        List<CredentialProviders.Entry> entries;
        try {
            entries = ask();
        } catch (InterruptedException e) {
            return;
        }
        Slog.i(TAG, mCaller.packageName + ": " + entries.size() + " entries of "
                + mAsk.size() + " providers" + (mPasskey != null ? ", and a passkey" : ""));
        switch (CredentialRules.next(entries.size(), mPasskey != null)) {
            case NONE -> error(PasskeyRules.GET_NO_CREDENTIAL,
                    "No credential provider has one for these options");
            case PASSKEY -> passkey();
            case ENTRY -> open(entries.get(0));
            case CHOOSE -> choose(entries);
        }
    }

    private List<CredentialProviders.Entry> ask() throws InterruptedException {
        synchronized (this) {
            if (mCallback == null) {
                return List.of();
            }
            mAsking = Thread.currentThread();
        }
        List<CredentialProviders.Entry> out = new ArrayList<>();
        try {
            for (CredentialProviders.Provider p : mAsk) {
                out.addAll(mProviders.ask(p, mOptions, mApp));
            }
        } finally {
            synchronized (this) {
                mAsking = null;
            }
        }
        return out;
    }

    private void choose(List<CredentialProviders.Entry> entries) {
        synchronized (this) {
            if (mCallback == null) {
                return;
            }
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.CHOOSE, mCaller);
        // "Sign in", in the framework's translations.
        Resources res = Resources.getSystem();
        int title = res.getIdentifier("kg_login_submit_button", "string", Packages.FRAMEWORK);
        m.name = title != 0 ? res.getString(title) : "";
        // Without a key the dialog does not offer to keep the answer.
        m.mode = "";
        m.targets = new ArrayList<>();
        for (CredentialProviders.Entry e : entries) {
            m.targets.add(new BrokerCodec.ChooseTarget(e.provider.service.getPackageName(),
                    e.provider.service.getClassName(), e.title));
        }
        if (mPasskey != null) {
            m.targets.add(new BrokerCodec.ChooseTarget("", PASSKEY, ""));
        }
        int chosen;
        try {
            Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
            if (b == null) {
                throw new IOException("sysd's broker channel is not connected");
            }
            // As long as the user takes.
            BrokerCodec.Message r = b.call(m, 0);
            if (r == null || r.kind != BrokerCodec.CHOSEN) {
                throw new IOException("the user cannot be asked");
            }
            chosen = r.index;
        } catch (IOException e) {
            Slog.w(TAG, "choice for " + mCaller.packageName + ": " + e.getMessage());
            error(PasskeyRules.GET_INTERRUPTED, "The choice could not be shown");
            return;
        }
        if (chosen >= 0 && chosen < entries.size()) {
            open(entries.get(chosen));
        } else if (chosen == entries.size() && mPasskey != null) {
            passkey();
        } else {
            error(PasskeyRules.GET_USER_CANCELED, "The user chose none");
        }
    }

    private void passkey() {
        synchronized (this) {
            if (mCallback == null) {
                return;
            }
            mPasskeyRequest = mPasskey.ask((error, json) -> {
                IGetCredentialCallback c = take();
                if (c != null) {
                    mPasskey.deliver(c, error, json);
                }
            });
        }
    }

    /** Opens the provider's screen for {@code e} on the app's activity. */
    private void open(CredentialProviders.Entry e) {
        ActivityTaskManagerService.ActivityRecord screen = ActivityTaskManagerService.answerTo(
                (code, data) -> onScreenResult(() -> result(code, data)));
        synchronized (this) {
            if (mCallback == null) {
                return;
            }
            mScreen = screen;
        }
        IntentSenders.Caller by = new IntentSenders.Caller(mCaller.uid);
        by.answer = screen;
        Intent fill = new Intent().putExtra(
                CredentialProviderService.EXTRA_GET_CREDENTIAL_REQUEST,
                new GetCredentialRequest(mApp, List.of(e.option)));
        int r;
        try {
            r = e.sender.dispatch(0, fill, null, null, null, by);
        } catch (RuntimeException ex) {
            Slog.w(TAG, "the screen of " + e.provider.service.getPackageName(), ex);
            r = ActivityManager.START_CANCELED;
        }
        if (!ActivityManager.isStartResultSuccessful(r)) {
            error(PasskeyRules.GET_INTERRUPTED, "The provider's screen could not be opened");
            return;
        }
        boolean over;
        Runnable early;
        synchronized (this) {
            over = mCallback == null;
            mOpened = true;
            early = mEarly;
            mEarly = null;
        }
        if (early != null) {
            onScreenResult(early);
        }
        if (over) {
            // Canceled while it was opened; nothing to do when it has answered.
            mAtm.finishFor(screen);
        }
    }

    /**
     * {@code read} when the screen was opened. A start that fails cancels
     * its result too, which is not the user's cancel. Under the activities'
     * lock.
     */
    private void onScreenResult(Runnable read) {
        synchronized (this) {
            if (!mOpened) {
                mEarly = read;
                return;
            }
        }
        sResults.execute(() -> {
            try {
                read.run();
            } catch (RuntimeException e) {
                Slog.w(TAG, "a provider's result: " + e.getClass().getSimpleName());
                error(GetCredentialException.TYPE_UNKNOWN, "The result cannot be read");
            }
        });
    }

    /** The provider's screen ended. */
    private void result(int code, Intent data) {
        GetCredentialException exception = null;
        GetCredentialResponse response = null;
        try {
            if (data != null) {
                exception = data.getSerializableExtra(
                        CredentialProviderService.EXTRA_GET_CREDENTIAL_EXCEPTION,
                        GetCredentialException.class);
                response = data.getParcelableExtra(
                        CredentialProviderService.EXTRA_GET_CREDENTIAL_RESPONSE,
                        GetCredentialResponse.class);
            }
        } catch (RuntimeException e) {
            // What the provider wrote cannot be read.
            Slog.w(TAG, "a provider's result: " + e.getClass().getSimpleName());
            response = null;
        }
        switch (CredentialRules.outcome(code, exception != null, response != null)) {
            case CANCELED -> error(PasskeyRules.GET_USER_CANCELED, "The user canceled");
            case NONE -> error(PasskeyRules.GET_NO_CREDENTIAL,
                    "The provider returned no credential");
            case EXCEPTION -> {
                IGetCredentialCallback c = take();
                if (c != null) {
                    Slog.i(TAG, mCaller.packageName + ": the provider answers with an error");
                    CredentialManagerService.getError(c, exception.getType(),
                            exception.getMessage());
                }
            }
            case RESPONSE -> {
                IGetCredentialCallback c = take();
                if (c != null) {
                    Slog.i(TAG, mCaller.packageName + ": a credential of a provider");
                    try {
                        c.onResponse(response);
                    } catch (RemoteException e) {
                        Slog.w(TAG, "the app is gone: " + e.getMessage());
                    }
                }
            }
        }
    }
}
