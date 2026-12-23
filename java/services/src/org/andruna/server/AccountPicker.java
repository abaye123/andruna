package org.andruna.server;

import android.accounts.Account;
import android.accounts.AccountAuthenticatorResponse;
import android.accounts.AccountManager;
import android.accounts.IAccountAuthenticatorResponse;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ResolveInfo;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * "Choose an account" (ADR 0238): {@code AccountManager}'s and Google Play
 * services' {@code newChooseAccountIntent}. sysd asks the user, for an app
 * without an account after Google's sign-in, and from then on the app sees
 * the account chosen. And Android's question whether an app gets a token of
 * an account (ADR 0245), which {@code getAuthToken} gives as an intent.
 */
final class AccountPicker {
    private static final String TAG = "AndrunaAccounts";
    /** The framework's own page (config_chooseTypeAndAccountActivity). */
    private static final ComponentName PAGE = new ComponentName(Packages.FRAMEWORK,
            "android.accounts.ChooseTypeAndAccountActivity");
    /**
     * Google Play services' names of it. microG's activity for them only
     * starts the framework's page.
     */
    private static final String GMS_ACTION = "com.google.android.gms.common.account.CHOOSE_ACCOUNT";
    private static final String GMS_TILES = GMS_ACTION + "_USERTILE";

    /** That activity, for an app that names it. */
    private static final ComponentName GMS_PAGE = new ComponentName(AccountManagerService.MICROG,
            "org.microg.tools.AccountPickerActivity");

    /** Android's question whether an app gets a token. */
    private static final ComponentName GRANT_PAGE = new ComponentName(Packages.FRAMEWORK,
            "android.accounts.GrantCredentialsPermissionActivity");
    // Its extras, which are not public.
    private static final String GRANT_ACCOUNT = "account";
    private static final String GRANT_TOKEN_TYPE = "authTokenType";
    private static final String GRANT_RESPONSE = "response";

    // The extras of ChooseTypeAndAccountActivity, which is not public.
    private static final String ACCOUNTS = "allowableAccounts";
    private static final String TYPES = "allowableAccountTypes";

    private AccountPicker() {}

    /** Whether {@code intent} opens the framework's page. */
    static boolean page(Intent intent) {
        return intent != null && PAGE.equals(intent.getComponent());
    }

    private static boolean grants(Intent intent) {
        return intent != null && GRANT_PAGE.equals(intent.getComponent());
    }

    /**
     * The question whether the app that starts it gets the tokens of
     * {@code tokenType}; {@code response} hears the answer.
     */
    static Intent grant(Account account, String tokenType,
            IAccountAuthenticatorResponse response) {
        return new Intent().setComponent(GRANT_PAGE)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(GRANT_ACCOUNT, account)
                .putExtra(GRANT_TOKEN_TYPE, tokenType)
                .putExtra(GRANT_RESPONSE, new AccountAuthenticatorResponse(response));
    }

    /** Whether {@code intent} asks for an account; {@code gms}: microG is there to be asked. */
    static boolean matches(Intent intent, boolean gms) {
        if (page(intent) || grants(intent)) {
            return true;
        }
        if (!gms || intent == null) {
            return false;
        }
        if (GMS_PAGE.equals(intent.getComponent())) {
            return true;
        }
        return intent.getComponent() == null
                && (GMS_ACTION.equals(intent.getAction()) || GMS_TILES.equals(intent.getAction()))
                && (intent.getPackage() == null
                        || AccountManagerService.MICROG.equals(intent.getPackage()));
    }

    /** What the package manager reports for the framework's page. */
    static ResolveInfo info() {
        ActivityInfo a = new ActivityInfo();
        a.packageName = PAGE.getPackageName();
        a.name = PAGE.getClassName();
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.applicationInfo = PlatformPackage.applicationInfo();
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = a;
        ri.isDefault = true;
        return ri;
    }

    /** The questions of an app that wait for the user, each with a thread. */
    private static final int MAX_WAITING = 8;
    private static final Map<Integer, Integer> sWaiting = new HashMap<>();

    /** Counts a question of {@code uid}; false when too many wait. */
    static boolean entered(int uid) {
        synchronized (sWaiting) {
            int n = sWaiting.getOrDefault(uid, 0);
            if (n >= MAX_WAITING) {
                return false;
            }
            sWaiting.put(uid, n + 1);
            return true;
        }
    }

    static void left(int uid) {
        synchronized (sWaiting) {
            sWaiting.computeIfPresent(uid, (u, n) -> n > 1 ? n - 1 : null);
        }
    }

    /**
     * Asks the user of {@code caller} on a thread of its own and gives
     * {@code answer} the result's data, or null when no account was chosen.
     */
    static void ask(BrokerCodec.Caller caller, Intent intent, Consumer<Intent> answer) {
        if (!entered(caller.uid)) {
            Slog.w(TAG, caller.packageName + " asks too much at once");
            answer.accept(null);
            return;
        }
        if (grants(intent)) {
            askForGrant(caller, intent, answer);
            return;
        }
        List<Account> accounts = null;
        String[] types = null;
        try {
            accounts = intent.getParcelableArrayListExtra(ACCOUNTS, Account.class);
            types = intent.getStringArrayExtra(TYPES);
        } catch (RuntimeException e) {
            Slog.w(TAG, "account choice of " + caller.packageName + ": " + e.getMessage());
        }
        List<AccountWire.Account> only = new ArrayList<>();
        for (Account a : accounts != null ? accounts : List.<Account>of()) {
            if (a != null) {
                only.add(new AccountWire.Account(a.name, a.type));
            }
        }
        List<String> of = new ArrayList<>();
        for (String t : types != null ? types : new String[0]) {
            if (t != null) {
                of.add(t);
            }
        }
        // An empty list allows none, no list allows all.
        byte[] request = AccountWire.choose(accounts != null, only, types != null, of);
        Thread t = new Thread(() -> {
            Intent data = null;
            try {
                data = choose(caller, request);
            } catch (IOException | RuntimeException | AccountWire.DecodeException e) {
                Slog.w(TAG, "account choice of " + caller.packageName + ": " + e.getMessage());
            }
            // Never the account's name.
            Slog.i(TAG, "account choice of " + caller.packageName + ": "
                    + (data != null ? "chosen" : "none"));
            left(caller.uid);
            answer.accept(data);
        }, "andruna-account-picker-" + caller.packageName);
        t.setDaemon(true);
        t.start();
    }

    /**
     * Asks whether {@code caller}, the app that starts the page, gets the
     * account's tokens: whatever the intent says, the question is about it.
     */
    private static void askForGrant(BrokerCodec.Caller caller, Intent intent,
            Consumer<Intent> answer) {
        AccountAuthenticatorResponse response = null;
        byte[] request = null;
        try {
            response = intent.getParcelableExtra(GRANT_RESPONSE,
                    AccountAuthenticatorResponse.class);
            Account a = intent.getParcelableExtra(GRANT_ACCOUNT, Account.class);
            String type = intent.getStringExtra(GRANT_TOKEN_TYPE);
            if (a != null && type != null) {
                request = AccountWire.grant(new AccountWire.Account(a.name, a.type), type);
            }
        } catch (RuntimeException e) {
            Slog.w(TAG, "token request of " + caller.packageName + ": " + e.getMessage());
        }
        AccountAuthenticatorResponse to = response;
        byte[] asked = request;
        Thread t = new Thread(() -> {
            boolean yes = false;
            try {
                yes = asked != null && send(caller, asked).number == 1;
            } catch (IOException | RuntimeException | AccountWire.DecodeException e) {
                Slog.w(TAG, "token request of " + caller.packageName + ": " + e.getMessage());
            }
            Intent data = yes ? new Intent().putExtra("retry", true) : null;
            try {
                if (to != null && yes) {
                    to.onResult(data.getExtras());
                } else if (to != null) {
                    to.onError(AccountManager.ERROR_CODE_CANCELED, "canceled");
                }
            } catch (RuntimeException e) {
                // The app gave a binder that is no response.
                Slog.w(TAG, "token request of " + caller.packageName + ": " + e.getMessage());
            }
            left(caller.uid);
            answer.accept(data);
        }, "andruna-account-grant-" + caller.packageName);
        t.setDaemon(true);
        t.start();
    }

    private static Intent choose(BrokerCodec.Caller caller, byte[] request)
            throws IOException, AccountWire.DecodeException {
        AccountWire.Response a = send(caller, request);
        if (a.accounts == null || a.accounts.isEmpty()) {
            return null;
        }
        return new Intent().putExtra(AccountManager.KEY_ACCOUNT_NAME, a.accounts.get(0).name)
                .putExtra(AccountManager.KEY_ACCOUNT_TYPE, a.accounts.get(0).type);
    }

    private static AccountWire.Response send(BrokerCodec.Caller caller, byte[] request)
            throws IOException, AccountWire.DecodeException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.ACCOUNT, caller);
        m.data = request;
        // As long as the user takes.
        BrokerCodec.Message r = b.call(m, 0);
        if (r.kind != BrokerCodec.ACCOUNT_REPLY || r.data == null) {
            throw new IOException("no account answer");
        }
        return AccountWire.decodeResponse(r.data);
    }
}
