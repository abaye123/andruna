package org.andruna.server;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.accounts.IAccountManager;
import android.accounts.IAccountManagerResponse;
import android.content.Intent;
import android.os.Bundle;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIAccountManager;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * {@code account} (ADR 0181): Android's account manager, with the accounts
 * kept by sysd. Each operation is an {@link AccountWire} request in a
 * {@link BrokerCodec#ACCOUNT} call for the calling app; sysd decides what
 * the caller may do (only microG, signed with its own key, is the Google
 * account's authenticator; an app reads only the tokens kept for it) and
 * keeps everything encrypted for the Windows user. This server keeps no
 * account data and never logs a password or token.
 *
 * <p>Only Google accounts exist. As on Android 8 and later, an app other
 * than the authenticator sees no account in the account lists (no
 * visibility is granted); Google sign-in in apps goes through microG.
 * {@code getAuthToken} answers with a token microG already issued for the
 * calling app; it does not ask the authenticator for a new one yet.
 */
public final class AccountManagerService extends UnsupportedIAccountManager {
    public static final String NAME = "account";
    private static final String TAG = "AndrunaAccounts";
    static final String GOOGLE = "com.google";
    /** microG's GmsCore, the Google account's authenticator. */
    static final String MICROG = "com.google.android.gms";
    private static final long CALL_TIMEOUT_MS = 10_000;

    private final Control mControl;
    private final Coverage mCoverage;
    private final Consumer<Intent> mBroadcast;
    private final Consumer<BrokerCodec.Message> mNoticeListener = this::onNotice;
    private Broker mNoticeSource;

    public AccountManagerService(Control control, Consumer<Intent> broadcast) {
        mControl = control;
        mBroadcast = broadcast;
        mCoverage = new Coverage("account", getClass(), IAccountManager.Stub.class);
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

    // --- the call to sysd -----------------------------------------------------

    /** Sends {@code request} for the calling app; null when sysd has no such account. */
    private AccountWire.Response ask(byte[] request) {
        listen();
        BrokerCodec.Caller caller = Broker.caller(mControl, null);
        Broker b = Broker.get(5_000);
        if (b == null) {
            throw new IllegalStateException("the account store is not reachable");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.ACCOUNT, caller);
        m.data = request;
        try {
            BrokerCodec.Message reply = b.call(m, CALL_TIMEOUT_MS);
            if (reply.kind != BrokerCodec.ACCOUNT_REPLY || reply.data == null) {
                throw new IllegalStateException("no account answer");
            }
            try {
                return AccountWire.decodeResponse(reply.data);
            } finally {
                Arrays.fill(reply.data, (byte) 0);
            }
        } catch (FileNotFoundException e) {
            return null;
        } catch (IOException | AccountWire.DecodeException e) {
            throw new IllegalStateException("account call failed: " + e.getMessage());
        } finally {
            Arrays.fill(request, (byte) 0);
        }
    }

    private static byte[] utf8(String s) {
        return s == null ? null : s.getBytes(StandardCharsets.UTF_8);
    }

    private static String text(byte[] b) {
        if (b == null) {
            return null;
        }
        String s = new String(b, StandardCharsets.UTF_8);
        Arrays.fill(b, (byte) 0);
        return s;
    }

    private static AccountWire.Account wire(Account a) {
        if (a == null) {
            throw new IllegalArgumentException("account is null");
        }
        return new AccountWire.Account(a.name, a.type);
    }

    private String value(byte[] request) {
        AccountWire.Response r = ask(request);
        return r == null ? null : text(r.value);
    }

    private boolean done(byte[] request) {
        AccountWire.Response r = ask(request);
        return r != null && r.kind == AccountWire.DONE;
    }

    // --- account lists ----------------------------------------------------------

    /** The accounts of {@code type} (null: all) the caller sees. */
    private Account[] visible(String type) {
        // sysd answers an app with what the user chose for it (ADR 0238);
        // the authenticator and the system see the accounts.
        AccountWire.Response r;
        try {
            r = ask(AccountWire.list());
        } catch (IllegalStateException e) {
            BrokerCodec.Caller caller = Broker.caller(mControl, null);
            if (caller.packageName.equals(MICROG)
                    || caller.uid == android.os.Process.SYSTEM_UID) {
                throw e;
            }
            // An app that sees no account must not end over it.
            Slog.w(TAG, "accounts of " + caller.packageName + ": " + e.getMessage());
            return new Account[0];
        }
        List<Account> out = new ArrayList<>();
        if (r != null && r.accounts != null) {
            for (AccountWire.Account a : r.accounts) {
                if (type == null || type.equals(a.type)) {
                    out.add(new Account(a.name, a.type));
                }
            }
        }
        return out.toArray(new Account[0]);
    }

    @Override
    public Account[] getAccountsAsUser(String accountType, int userId, String opPackageName) {
        return visible(accountType);
    }

    @Override
    public Account[] getAccountsForPackage(String packageName, int uid, String opPackageName) {
        return visible(null);
    }

    @Override
    public Account[] getAccountsByTypeForPackage(String type, String packageName,
            String opPackageName) {
        return visible(type);
    }

    // --- the authenticator's operations (sysd refuses other callers) -------------

    @Override
    public boolean addAccountExplicitly(Account account, String password, Bundle extras,
            String opPackageName) {
        List<String> keys = new ArrayList<>();
        List<byte[]> values = new ArrayList<>();
        if (extras != null) {
            for (String k : extras.keySet()) {
                Object v = extras.get(k);
                if (v != null) {
                    keys.add(k);
                    values.add(utf8(v.toString()));
                }
            }
        }
        byte[] pw = password == null ? new byte[0] : utf8(password);
        try {
            boolean ok = done(AccountWire.add(wire(account), pw, keys, values));
            if (ok) {
                Slog.i(TAG, "account added");
                accountsChanged();
            }
            return ok;
        } catch (IllegalArgumentException e) {
            // The account exists, or one Google account is kept already.
            Slog.w(TAG, "account not added: " + e.getMessage());
            return false;
        } finally {
            Arrays.fill(pw, (byte) 0);
            for (byte[] v : values) {
                Arrays.fill(v, (byte) 0);
            }
        }
    }

    @Override
    public boolean addAccountExplicitlyWithVisibility(Account account, String password,
            Bundle extras, Map visibility, String opPackageName) {
        return addAccountExplicitly(account, password, extras, opPackageName);
    }

    @Override
    public boolean removeAccountExplicitly(Account account) {
        boolean ok = done(AccountWire.remove(wire(account)));
        if (ok) {
            accountsChanged();
        }
        return ok;
    }

    @Override
    public String getPassword(Account account) {
        return value(AccountWire.get(wire(account), ""));
    }

    @Override
    public void setPassword(Account account, String password) {
        done(AccountWire.set(wire(account), "", utf8(password)));
    }

    @Override
    public void clearPassword(Account account) {
        done(AccountWire.set(wire(account), "", null));
    }

    @Override
    public String getUserData(Account account, String key) {
        if (key == null || key.isEmpty()) {
            throw new IllegalArgumentException("key is empty");
        }
        return value(AccountWire.get(wire(account), key));
    }

    @Override
    public void setUserData(Account account, String key, String value) {
        if (key == null || key.isEmpty()) {
            throw new IllegalArgumentException("key is empty");
        }
        done(AccountWire.set(wire(account), key, utf8(value)));
    }

    // --- tokens ---------------------------------------------------------------

    @Override
    public String peekAuthToken(Account account, String authTokenType) {
        String pkg = Broker.caller(mControl, null).packageName;
        return value(AccountWire.token(wire(account), authTokenType, pkg));
    }

    @Override
    public void setAuthToken(Account account, String authTokenType, String authToken) {
        String pkg = Broker.caller(mControl, null).packageName;
        done(AccountWire.setToken(wire(account), authTokenType, pkg, utf8(authToken)));
    }

    @Override
    public void invalidateAuthToken(String accountType, String authToken) {
        if (authToken == null) {
            return;
        }
        done(AccountWire.invalidate(accountType, utf8(authToken)));
    }

    @Override
    public void getAuthToken(IAccountManagerResponse response, Account account,
            String authTokenType, boolean notifyOnAuthFailure, boolean expectActivityLaunch,
            Bundle options) {
        String token;
        try {
            token = peekAuthToken(account, authTokenType);
        } catch (RuntimeException e) {
            reply(response, null, AccountManager.ERROR_CODE_REMOTE_EXCEPTION, e.getMessage());
            return;
        }
        if (token == null) {
            reply(response, null, AccountManager.ERROR_CODE_UNSUPPORTED_OPERATION,
                    "no token was issued for this app; new tokens come from Google services");
            return;
        }
        Bundle b = new Bundle();
        b.putString(AccountManager.KEY_ACCOUNT_NAME, account.name);
        b.putString(AccountManager.KEY_ACCOUNT_TYPE, account.type);
        b.putString(AccountManager.KEY_AUTHTOKEN, token);
        reply(response, b, 0, null);
    }

    private static void reply(IAccountManagerResponse r, Bundle result, int code, String msg) {
        if (r == null) {
            return;
        }
        try {
            if (result != null) {
                r.onResult(result);
            } else {
                r.onError(code, msg);
            }
        } catch (RemoteException e) {
            // The app is gone.
        }
    }

    @Override
    public void registerAccountListener(String[] accountTypes, String opPackageName) {
        // LOGIN_ACCOUNTS_CHANGED goes to every app's registered receivers.
    }

    @Override
    public void unregisterAccountListener(String[] accountTypes, String opPackageName) {
    }

    // --- changes --------------------------------------------------------------

    private void accountsChanged() {
        mBroadcast.accept(new Intent(AccountManager.LOGIN_ACCOUNTS_CHANGED_ACTION));
    }

    /** Hears sysd's notices on the current broker channel (once per channel). */
    private void listen() {
        Broker b = Broker.get(0);
        if (b == null) {
            return;
        }
        synchronized (this) {
            if (mNoticeSource != b) {
                mNoticeSource = b;
                b.addNoticeListener(mNoticeListener);
            }
        }
    }

    /** {@code ACCOUNTS_CHANGED}: the user signed out in the management app. */
    void onNotice(BrokerCodec.Message m) {
        if (m.kind == BrokerCodec.ACCOUNTS_CHANGED) {
            Slog.i(TAG, "accounts changed in sysd");
            mBroadcast.accept(new Intent(AccountManager.LOGIN_ACCOUNTS_CHANGED_ACTION));
        }
    }
}
