package org.andruna.server;

import android.accounts.AbstractAccountAuthenticator;
import android.accounts.Account;
import android.accounts.AccountManager;
import android.accounts.AuthenticatorDescription;
import android.accounts.IAccountAuthenticatorResponse;
import android.accounts.IAccountManager;
import android.accounts.IAccountManagerResponse;
import android.content.Intent;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIAccountManager;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.CopyOnWriteArrayList;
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
 * <p>The Google account: as on Android 8 and later, an app sees it when the
 * user chose it for the app (ADR 0238). {@code getAuthToken} answers with a
 * token microG already issued for the calling app; Google sign-in in apps
 * goes through microG, whose authenticator is not asked.
 *
 * <p>Accounts of the types apps define (ADR 0245): sysd says who manages and
 * who sees them; what only the authenticator knows is asked in an
 * {@link AccountSession}.
 *
 * <p>Not implemented, as Android's unsupported path: sessions in two steps
 * ({@code startAddAccountSession} and the like), and what only Android's own
 * apps may call.
 */
public final class AccountManagerService extends UnsupportedIAccountManager {
    public static final String NAME = "account";
    private static final String TAG = "AndrunaAccounts";
    static final String GOOGLE = "com.google";
    /** microG's GmsCore, the Google account's authenticator. */
    static final String MICROG = "com.google.android.gms";
    private static final long CALL_TIMEOUT_MS = 10_000;
    /** The most listeners of one app. */
    private static final int MAX_LISTENERS = 100;

    private final Control mControl;
    static final BrokerCodec.Caller SYSTEM =
            new BrokerCodec.Caller(Process.SYSTEM_UID, Packages.FRAMEWORK);

    /** Whether the user works with the app of a uid now. */
    interface Foreground {
        boolean is(int uid);
    }

    /** An app that hears of the accounts it sees ({@code addOnAccountsUpdatedListener}). */
    private static final class Listener {
        final BrokerCodec.Caller app;
        /** Null: every type. */
        final Set<String> types;
        Set<AccountWire.Account> seen;
        /** How often it is registered: told once, gone after as many ends. */
        int count = 1;

        Listener(BrokerCodec.Caller app, String[] types) {
            this.app = app;
            this.types = types == null ? null : new HashSet<>(Arrays.asList(types));
        }

        boolean is(BrokerCodec.Caller other, String[] of) {
            return app.uid == other.uid && Objects.equals(types,
                    of == null ? null : new HashSet<>(Arrays.asList(of)));
        }
    }

    private final Coverage mCoverage;
    private final Consumer<Intent> mBroadcast;
    private final AccountSession.Env mEnv;
    private final Foreground mForeground;
    private final CustomTokens mCustomTokens = new CustomTokens();
    /** Used on the handler's thread only. */
    private final List<Listener> mListeners = new ArrayList<>();
    private final List<Runnable> mChangeListeners = new CopyOnWriteArrayList<>();
    private final Consumer<BrokerCodec.Message> mNoticeListener = this::onNotice;
    private Broker mNoticeSource;

    AccountManagerService(Control control, Packages packages, AccountSession.Services services,
            Foreground foreground, Consumer<Intent> broadcast) {
        mControl = control;
        mBroadcast = broadcast;
        mForeground = foreground;
        HandlerThread t = new HandlerThread("andruna-accounts");
        t.start();
        mEnv = new AccountSession.Env(control, packages, services, new Handler(t.getLooper()));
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

    private BrokerCodec.Caller caller() {
        return Broker.caller(mControl, null);
    }

    /** Sends {@code request} for the calling app; null when sysd has no such account. */
    private AccountWire.Response ask(byte[] request) {
        return ask(caller(), request);
    }

    AccountWire.Response ask(BrokerCodec.Caller caller, byte[] request) {
        return ask(caller, request, CALL_TIMEOUT_MS);
    }

    private AccountWire.Response ask(BrokerCodec.Caller caller, byte[] request, long timeoutMs) {
        listen();
        Broker b = Broker.get(5_000);
        if (b == null) {
            throw new IllegalStateException("the account store is not reachable");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.ACCOUNT, caller);
        m.data = request;
        try {
            BrokerCodec.Message reply = b.call(m, timeoutMs);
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
        } catch (RuntimeException e) {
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
    public AuthenticatorDescription[] getAuthenticatorTypes(int userId) {
        AccountWire.Response r = ask(AccountWire.plain(AccountWire.AUTHENTICATORS));
        List<AuthenticatorDescription> out = new ArrayList<>();
        if (r != null && r.authenticators != null) {
            for (AccountWire.Authenticator a : r.authenticators) {
                out.add(new AuthenticatorDescription(a.type, a.packageName, a.label, a.icon,
                        a.smallIcon, a.preferences, a.customTokens));
            }
        }
        return out.toArray(new AuthenticatorDescription[0]);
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
        return add(account, password, extras, null);
    }

    @Override
    public boolean addAccountExplicitlyWithVisibility(Account account, String password,
            Bundle extras, Map visibility, String opPackageName) {
        return add(account, password, extras, visibility);
    }

    private boolean add(Account account, String password, Bundle extras, Map<?, ?> visibility) {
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
        List<String> packages = new ArrayList<>();
        List<Integer> visible = new ArrayList<>();
        for (Map.Entry<?, ?> e : visibility != null ? visibility.entrySet()
                : Map.of().entrySet()) {
            if (e.getKey() instanceof String p && e.getValue() instanceof Integer v) {
                packages.add(p);
                visible.add(v);
            }
        }
        byte[] pw = password == null ? new byte[0] : utf8(password);
        try {
            boolean ok = done(packages.isEmpty()
                    ? AccountWire.add(wire(account), pw, keys, values)
                    : AccountWire.addVisible(wire(account), pw, keys, values, packages, visible));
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
    public boolean removeAccountExplicitly(Account account) {
        return remove(caller(), account);
    }

    private boolean remove(BrokerCodec.Caller caller, Account account) {
        AccountWire.Response r = ask(caller, AccountWire.remove(wire(account)));
        boolean ok = r != null && r.kind == AccountWire.DONE;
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
        passwordChanged(account);
    }

    @Override
    public void clearPassword(Account account) {
        done(AccountWire.set(wire(account), "", null));
        passwordChanged(account);
    }

    private void passwordChanged(Account account) {
        if (!GOOGLE.equals(account.type)) {
            mCustomTokens.clear();
        }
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
        mCustomTokens.invalidate(accountType, authToken);
        done(AccountWire.invalidate(accountType, utf8(authToken)));
    }

    @Override
    public void getAuthToken(IAccountManagerResponse response, Account account,
            String authTokenType, boolean notifyOnAuthFailure, boolean expectActivityLaunch,
            Bundle options) {
        requireResponse(response);
        if (account == null || authTokenType == null) {
            reply(response, null, AccountManager.ERROR_CODE_BAD_ARGUMENTS,
                    account == null ? "account is null" : "authTokenType is null");
            return;
        }
        if (!GOOGLE.equals(account.type)) {
            appToken(response, account, authTokenType, notifyOnAuthFailure,
                    expectActivityLaunch, options);
            return;
        }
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
        reply(response, token(account, token), 0, null);
    }

    private static Bundle named(Account account) {
        Bundle b = new Bundle();
        b.putString(AccountManager.KEY_ACCOUNT_NAME, account.name);
        b.putString(AccountManager.KEY_ACCOUNT_TYPE, account.type);
        return b;
    }

    private static Bundle token(Account account, String token) {
        Bundle b = named(account);
        b.putString(AccountManager.KEY_AUTHTOKEN, token);
        return b;
    }

    private static Bundle bool(boolean v) {
        Bundle b = new Bundle();
        b.putBoolean(AccountManager.KEY_BOOLEAN_RESULT, v);
        return b;
    }

    /** What an authenticator is told of the caller: as sysd identified it. */
    private static Bundle options(Bundle given, BrokerCodec.Caller caller) {
        Bundle b = given != null ? new Bundle(given) : new Bundle();
        b.putInt(AccountManager.KEY_CALLER_UID, caller.uid);
        b.putInt(AccountManager.KEY_CALLER_PID, Binder.getCallingPid());
        b.putString(AccountManager.KEY_ANDROID_PACKAGE_NAME, caller.packageName);
        return b;
    }

    private static void requireResponse(IAccountManagerResponse response) {
        if (response == null) {
            throw new IllegalArgumentException("response is null");
        }
    }

    /**
     * The authenticator's service for {@code action}, when {@code caller} may
     * ask it that; null after {@code client} was told why there is none. A
     * caller that does not manage the type gets the SecurityException.
     */
    private AccountWire.Session begin(AccountSession.Client client, BrokerCodec.Caller caller,
            int action, String type, String name, String tokenType) {
        AccountWire.Response r;
        try {
            r = ask(caller, AccountWire.begin(action, type, name,
                    tokenType != null ? tokenType : ""));
        } catch (UnsupportedOperationException | IllegalStateException e) {
            client.onError(AccountManager.ERROR_CODE_UNSUPPORTED_OPERATION,
                    "not for accounts of this type");
            return null;
        }
        if (r == null || r.session == null) {
            // Android's answer when no authenticator can be bound.
            client.onError(AccountManager.ERROR_CODE_REMOTE_EXCEPTION, "bind failure");
            return null;
        }
        return r.session;
    }

    /** {@link #getAuthToken} for the type of an app. */
    private void appToken(IAccountManagerResponse response, Account account, String tokenType,
            boolean notify, boolean activity, Bundle given) {
        BrokerCodec.Caller caller = caller();
        AccountSession.Client client = AccountSession.client(response);
        AccountWire.Session s = begin(client, caller, AccountWire.GET_AUTH_TOKEN, account.type,
                account.name, tokenType);
        if (s == null) {
            return;
        }
        if (s.customTokens) {
            CustomTokens.Token t = mCustomTokens.get(wire(account), tokenType, caller.uid,
                    System.currentTimeMillis());
            if (t != null) {
                Bundle b = token(account, t.token);
                b.putLong(AbstractAccountAuthenticator.KEY_CUSTOM_TOKEN_EXPIRY, t.expiresMs);
                client.onResult(b);
                return;
            }
        } else if (!s.granted) {
            // The user is asked when the app starts it (AccountPicker).
            askForGrant(client, account, tokenType);
            return;
        } else {
            AccountWire.Response r = ask(caller,
                    AccountWire.token(wire(account), tokenType, caller.packageName));
            String token = r == null ? null : text(r.value);
            if (token != null) {
                client.onResult(token(account, token));
                return;
            }
        }
        Bundle options = options(given, caller);
        if (notify) {
            options.putBoolean(AccountManager.KEY_NOTIFY_ON_FAILURE, true);
        }
        AccountSession.start(mEnv, s, activity, client,
                (a, to) -> a.getAuthToken(to, account, tokenType, options),
                result -> keepToken(s, caller, account.type, tokenType, result));
    }

    /** Keeps the token an authenticator gave; null when it is not one. */
    private Bundle keepToken(AccountWire.Session s, BrokerCodec.Caller caller, String asked,
            String tokenType, Bundle result) {
        String token = result.getString(AccountManager.KEY_AUTHTOKEN);
        if (token == null) {
            // "retry", or what the authenticator says instead.
            return result;
        }
        String name = result.getString(AccountManager.KEY_ACCOUNT_NAME);
        String type = result.getString(AccountManager.KEY_ACCOUNT_TYPE);
        if (name == null || name.isEmpty() || !asked.equals(type)) {
            // Never for a type it was not asked about.
            return null;
        }
        AccountWire.Account account = new AccountWire.Account(name, type);
        if (!s.customTokens) {
            // sysd keeps it only for a type this authenticator owns. An
            // account that is gone meanwhile keeps none.
            ask(SYSTEM, AccountWire.setToken(account, tokenType, s.packageName, utf8(token)));
        } else {
            long expires = result.getLong(AbstractAccountAuthenticator.KEY_CUSTOM_TOKEN_EXPIRY, 0);
            if (expires > System.currentTimeMillis()) {
                mCustomTokens.put(account, tokenType, caller.uid, token, expires);
            }
        }
        return result;
    }

    /**
     * Gives {@code client} the intent of Android's question whether the app
     * gets the account's token. What the user says comes to the same client,
     * as {@code retry}, and it asks for the token again.
     */
    private static void askForGrant(AccountSession.Client client, Account account,
            String tokenType) {
        IAccountAuthenticatorResponse answer = new IAccountAuthenticatorResponse.Stub() {
            @Override
            public void onResult(Bundle result) {
                if (Binder.getCallingUid() == Process.SYSTEM_UID) {
                    client.onResult(result);
                }
            }

            @Override
            public void onRequestContinued() {
            }

            @Override
            public void onError(int code, String message) {
                if (Binder.getCallingUid() == Process.SYSTEM_UID) {
                    client.onError(code, message);
                }
            }
        };
        Bundle b = new Bundle();
        b.putParcelable(AccountManager.KEY_INTENT,
                AccountPicker.grant(account, tokenType, answer));
        client.onResult(b);
    }

    // --- what the authenticator is asked ------------------------------------------

    @Override
    public void addAccount(IAccountManagerResponse response, String accountType,
            String authTokenType, String[] requiredFeatures, boolean expectActivityLaunch,
            Bundle options) {
        requireResponse(response);
        requireType(accountType);
        BrokerCodec.Caller caller = caller();
        AccountSession.Client client = AccountSession.client(response);
        AccountWire.Session s = begin(client, caller, AccountWire.ADD_ACCOUNT, accountType, null,
                authTokenType);
        if (s != null) {
            Bundle o = options(options, caller);
            AccountSession.start(mEnv, s, expectActivityLaunch, client, (a, to) ->
                    a.addAccount(to, accountType, authTokenType, requiredFeatures, o), r -> r);
        }
    }

    @Override
    public void confirmCredentialsAsUser(IAccountManagerResponse response, Account account,
            Bundle options, boolean expectActivityLaunch, int userId) {
        about(response, account, AccountWire.CONFIRM_CREDENTIALS, expectActivityLaunch,
                (a, to) -> a.confirmCredentials(to, account, options), r -> r);
    }

    @Override
    public void updateCredentials(IAccountManagerResponse response, Account account,
            String authTokenType, boolean expectActivityLaunch, Bundle options) {
        about(response, account, AccountWire.UPDATE_CREDENTIALS, expectActivityLaunch,
                (a, to) -> a.updateCredentials(to, account, authTokenType, options), r -> r);
    }

    @Override
    public void editProperties(IAccountManagerResponse response, String accountType,
            boolean expectActivityLaunch) {
        requireResponse(response);
        requireType(accountType);
        AccountSession.Client client = AccountSession.client(response);
        AccountWire.Session s = begin(client, caller(), AccountWire.EDIT_PROPERTIES, accountType,
                null, null);
        if (s != null) {
            AccountSession.start(mEnv, s, expectActivityLaunch, client,
                    (a, to) -> a.editProperties(to, accountType), r -> r);
        }
    }

    @Override
    public void hasFeatures(IAccountManagerResponse response, Account account, String[] features,
            int userId, String opPackageName) {
        if (features == null) {
            throw new IllegalArgumentException("features is null");
        }
        about(response, account, AccountWire.HAS_FEATURES, false,
                (a, to) -> a.hasFeatures(to, account, features),
                AccountManagerService::booleanOf);
    }

    @Override
    public void removeAccountAsUser(IAccountManagerResponse response, Account account,
            boolean expectActivityLaunch, int userId) {
        BrokerCodec.Caller caller = caller();
        about(response, account, AccountWire.REMOVE_ACCOUNT, expectActivityLaunch,
                (a, to) -> a.getAccountRemovalAllowed(to, account), r -> {
                    Bundle allowed = booleanOf(r);
                    if (allowed == null
                            || !allowed.getBoolean(AccountManager.KEY_BOOLEAN_RESULT)) {
                        return allowed;
                    }
                    return bool(remove(caller, account));
                });
    }

    /** The boolean an authenticator answered, or null when it is none. */
    private static Bundle booleanOf(Bundle r) {
        return r.containsKey(AccountManager.KEY_BOOLEAN_RESULT)
                ? bool(r.getBoolean(AccountManager.KEY_BOOLEAN_RESULT)) : null;
    }

    /** Asks the authenticator about one account. */
    private void about(IAccountManagerResponse response, Account account, int action,
            boolean activity, AccountSession.Question question, AccountSession.Answer answer) {
        requireResponse(response);
        AccountWire.Account a = wire(account);
        AccountSession.Client client = AccountSession.client(response);
        AccountWire.Session s = begin(client, caller(), action, a.type, a.name, null);
        if (s != null) {
            AccountSession.start(mEnv, s, activity, client, question, answer);
        }
    }

    private static void requireType(String accountType) {
        if (accountType == null) {
            throw new IllegalArgumentException("accountType is null");
        }
    }

    @Override
    public void getAccountsByFeatures(IAccountManagerResponse response, String accountType,
            String[] features, String opPackageName) {
        requireResponse(response);
        requireType(accountType);
        withFeatures(caller(), visible(accountType), features, AccountSession.client(response),
                found -> {
                    Bundle b = new Bundle();
                    b.putParcelableArray(AccountManager.KEY_ACCOUNTS,
                            found.toArray(new Account[0]));
                    reply(response, b, 0, null);
                });
    }

    /** Gives {@code then} those of {@code accounts} that have {@code features}. */
    private void withFeatures(BrokerCodec.Caller caller, Account[] accounts, String[] features,
            AccountSession.Client client, Consumer<List<Account>> then) {
        if (features == null || features.length == 0) {
            then.accept(Arrays.asList(accounts));
            return;
        }
        nextWithFeatures(caller, accounts, 0, features, client, new ArrayList<>(), then);
    }

    /** One account after another, as Android asks them. */
    private void nextWithFeatures(BrokerCodec.Caller caller, Account[] accounts, int i,
            String[] features, AccountSession.Client client, List<Account> found,
            Consumer<List<Account>> then) {
        if (i >= accounts.length) {
            then.accept(found);
            return;
        }
        Account account = accounts[i];
        AccountSession.Client one = new AccountSession.Client() {
            @Override
            public void onResult(Bundle result) {
                if (result.getBoolean(AccountManager.KEY_BOOLEAN_RESULT)) {
                    found.add(account);
                }
                nextWithFeatures(caller, accounts, i + 1, features, client, found, then);
            }

            @Override
            public void onError(int code, String message) {
                client.onError(code, message);
            }

            @Override
            public IBinder binder() {
                return client.binder();
            }
        };
        AccountWire.Session s = begin(one, caller, AccountWire.HAS_FEATURES, account.type,
                account.name, null);
        if (s != null) {
            AccountSession.start(mEnv, s, false, one,
                    (a, to) -> a.hasFeatures(to, account, features),
                    AccountManagerService::booleanOf);
        }
    }

    /**
     * The one account of a type an app works with: the only one it sees with
     * the features, else the one the user chooses, else an empty answer.
     */
    @Override
    public void getAccountByTypeAndFeatures(IAccountManagerResponse response, String accountType,
            String[] features, String opPackageName) {
        requireResponse(response);
        requireType(accountType);
        BrokerCodec.Caller caller = caller();
        withFeatures(caller, visible(accountType), features, AccountSession.client(response),
                found -> {
                    if (found.size() == 1) {
                        reply(response, named(found.get(0)), 0, null);
                        return;
                    }
                    if (!mForeground.is(caller.uid)) {
                        // No question over what the user does meanwhile.
                        reply(response, new Bundle(), 0, null);
                        return;
                    }
                    List<AccountWire.Account> of = new ArrayList<>();
                    for (Account a : found) {
                        of.add(wire(a));
                    }
                    if (!AccountPicker.entered(caller.uid)) {
                        reply(response, new Bundle(), 0, null);
                        return;
                    }
                    Thread t = new Thread(() -> choose(response, caller, of, accountType),
                            "andruna-account-choice");
                    t.setDaemon(true);
                    t.start();
                });
    }

    private void choose(IAccountManagerResponse response, BrokerCodec.Caller caller,
            List<AccountWire.Account> among, String type) {
        try {
            // As long as the user takes.
            AccountWire.Response r = ask(caller, AccountWire.choose(!among.isEmpty(), among,
                    true, List.of(type)), 0);
            if (r != null && r.accounts != null && !r.accounts.isEmpty()) {
                AccountWire.Account a = r.accounts.get(0);
                reply(response, named(new Account(a.name, a.type)), 0, null);
                return;
            }
        } catch (RuntimeException e) {
            Slog.w(TAG, "account choice of " + caller.packageName + ": " + e.getMessage());
        } finally {
            AccountPicker.left(caller.uid);
        }
        reply(response, new Bundle(), 0, null);
    }

    // --- names and visibility -------------------------------------------------------

    @Override
    public void renameAccount(IAccountManagerResponse response, Account accountToRename,
            String newName) {
        requireResponse(response);
        AccountWire.Account a = wire(accountToRename);
        if (newName == null || newName.isEmpty()) {
            throw new IllegalArgumentException("newName is empty");
        }
        boolean ok;
        try {
            ok = done(AccountWire.rename(a, newName));
        } catch (IllegalArgumentException | UnsupportedOperationException e) {
            ok = false;
        }
        if (!ok) {
            // The old account, as Android answers a name that is taken.
            reply(response, named(accountToRename), 0, null);
            return;
        }
        accountsChanged();
        reply(response, named(new Account(newName, a.type)), 0, null);
    }

    @Override
    public String getPreviousName(Account account) {
        return value(AccountWire.about(AccountWire.PREVIOUS_NAME, wire(account)));
    }

    @Override
    public boolean accountAuthenticated(Account account) {
        // Only who manages the account may say so; when is not kept.
        return ask(AccountWire.visibility(wire(account), caller().packageName)) != null;
    }

    @Override
    public Map<String, Integer> getPackagesAndVisibilityForAccount(Account account) {
        AccountWire.Response r = ask(AccountWire.about(AccountWire.PACKAGES, wire(account)));
        Map<String, Integer> out = new HashMap<>();
        for (int i = 0; r != null && i < r.packages.size(); i++) {
            out.put(r.packages.get(i), r.numbers.get(i));
        }
        return out;
    }

    @Override
    public boolean setAccountVisibility(Account a, String packageName, int newVisibility) {
        if (packageName == null) {
            throw new NullPointerException("packageName cannot be null");
        }
        AccountWire.Response r = ask(AccountWire.setVisibility(wire(a), packageName,
                newVisibility));
        boolean ok = r != null && r.number != 0;
        if (ok) {
            accountsChanged();
        }
        return ok;
    }

    @Override
    public int getAccountVisibility(Account a, String packageName) {
        if (packageName == null) {
            throw new NullPointerException("packageName cannot be null");
        }
        AccountWire.Response r = ask(AccountWire.visibility(wire(a), packageName));
        return r != null ? r.number : AccountManager.VISIBILITY_NOT_VISIBLE;
    }

    @Override
    public Map<Account, Integer> getAccountsAndVisibilityForPackage(String packageName,
            String accountType) {
        AccountWire.Response r = ask(AccountWire.accountsFor(packageName, accountType));
        Map<Account, Integer> out = new LinkedHashMap<>();
        for (int i = 0; r != null && i < r.accounts.size(); i++) {
            AccountWire.Account a = r.accounts.get(i);
            out.put(new Account(a.name, a.type), r.numbers.get(i));
        }
        return out;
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
        } catch (RemoteException | RuntimeException e) {
            // The app is gone, or gave a binder that is no response.
        }
    }

    // --- changes --------------------------------------------------------------

    @Override
    public void registerAccountListener(String[] accountTypes, String opPackageName) {
        BrokerCodec.Caller caller = Broker.caller(mControl, opPackageName);
        Listener l = new Listener(caller, accountTypes);
        l.seen = seenBy(l);
        mEnv.handler.post(() -> {
            for (Listener o : mListeners) {
                if (o.is(caller, accountTypes)) {
                    o.count++;
                    return;
                }
            }
            if (mListeners.stream().filter(o -> o.app.uid == caller.uid).count()
                    < MAX_LISTENERS) {
                mListeners.add(l);
            }
        });
    }

    @Override
    public void unregisterAccountListener(String[] accountTypes, String opPackageName) {
        BrokerCodec.Caller caller = Broker.caller(mControl, opPackageName);
        mEnv.handler.post(() -> {
            for (int i = 0; i < mListeners.size(); i++) {
                if (mListeners.get(i).is(caller, accountTypes)) {
                    if (--mListeners.get(i).count == 0) {
                        mListeners.remove(i);
                    }
                    return;
                }
            }
        });
    }

    /** The accounts a listener's app sees of its types; null when it is gone. */
    private Set<AccountWire.Account> seenBy(Listener l) {
        try {
            AccountWire.Response r = ask(l.app, AccountWire.list());
            Set<AccountWire.Account> out = new HashSet<>();
            for (AccountWire.Account a : r != null && r.accounts != null ? r.accounts
                    : List.<AccountWire.Account>of()) {
                if (l.types == null || l.types.contains(a.type)) {
                    out.add(a);
                }
            }
            return out;
        } catch (SecurityException e) {
            return null;
        }
    }

    /** Runs {@code r} on a thread of its own after every change of the accounts. */
    void addChangeListener(Runnable r) {
        mChangeListeners.add(r);
    }

    private void accountsChanged() {
        mCustomTokens.clear();
        mBroadcast.accept(new Intent(AccountManager.LOGIN_ACCOUNTS_CHANGED_ACTION));
        mEnv.handler.post(() -> {
            try {
                tellRemoved();
            } catch (RuntimeException e) {
                Slog.w(TAG, "removed accounts: " + e.getMessage());
            }
            mListeners.removeIf(l -> {
                Set<AccountWire.Account> now;
                try {
                    now = seenBy(l);
                } catch (RuntimeException e) {
                    Slog.w(TAG, "accounts of " + l.app.packageName + ": " + e.getMessage());
                    return false;
                }
                if (now == null) {
                    return true;
                }
                if (!now.equals(l.seen)) {
                    l.seen = now;
                    mBroadcast.accept(new Intent(AccountManager.ACTION_VISIBLE_ACCOUNTS_CHANGED)
                            .setPackage(l.app.packageName));
                }
                return false;
            });
            mChangeListeners.forEach(Runnable::run);
        });
    }

    /** ACTION_ACCOUNT_REMOVED, to the apps that saw an account that is gone. */
    private void tellRemoved() {
        AccountWire.Response r = ask(SYSTEM, AccountWire.plain(AccountWire.TAKE_REMOVED));
        for (int i = 0; r != null && i < r.accounts.size(); i++) {
            AccountWire.Account a = r.accounts.get(i);
            mBroadcast.accept(new Intent(AccountManager.ACTION_ACCOUNT_REMOVED)
                    .setPackage(r.packages.get(i))
                    .putExtra(AccountManager.KEY_ACCOUNT_NAME, a.name)
                    .putExtra(AccountManager.KEY_ACCOUNT_TYPE, a.type));
        }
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

    /**
     * {@code ACCOUNTS_CHANGED}: the user changed them in the management app,
     * or an app with accounts was uninstalled.
     */
    void onNotice(BrokerCodec.Message m) {
        if (m.kind == BrokerCodec.ACCOUNTS_CHANGED) {
            Slog.i(TAG, "accounts changed in sysd");
            accountsChanged();
        }
    }
}
