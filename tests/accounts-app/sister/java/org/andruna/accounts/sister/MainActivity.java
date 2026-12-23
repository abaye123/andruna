package org.andruna.accounts.sister;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.util.Log;

import java.util.Arrays;
import java.util.TreeSet;
import java.util.concurrent.TimeUnit;

/**
 * An app with the certificate of the accounts' authenticator, for
 * crates/andruna-sysd/tests/accounts_app.rs: it manages the accounts as the
 * authenticator's app does.
 * Each check is logged as a warning: "accounts-sister: ok ..." or "accounts-sister: FAILED ...".
 */
public class MainActivity extends Activity {
    static final String TYPE = "org.andruna.example";
    static final String DATA = "org.andruna.example.data";

    static void check(String what, Object got, Object want) {
        Log.w("Accounts", "accounts-sister: " + (want.equals(got) ? "ok " + what
                : "FAILED " + what + ": " + got + ", not " + want));
    }

    /** A call, for what it throws. */
    interface Call {
        Object call() throws Exception;
    }

    /** The simple name of what {@code c} throws, or its result. */
    static String result(Call c) {
        try {
            return String.valueOf(c.call());
        } catch (Exception e) {
            return e.getClass().getSimpleName();
        }
    }

    static Account account(String name) {
        return new Account(name, TYPE);
    }

    /** The accounts of the type that this app sees. */
    static String names(AccountManager am) {
        TreeSet<String> out = new TreeSet<>();
        for (Account a : am.getAccountsByType(TYPE)) {
            out.add(a.name);
        }
        return out.toString();
    }

    static Bundle get(android.accounts.AccountManagerFuture<Bundle> f) throws Exception {
        return f.getResult(60, TimeUnit.SECONDS);
    }

    static String token(AccountManager am, String name, String type) {
        return result(() -> get(am.getAuthToken(account(name), type, null, false, null, null))
                .getString(AccountManager.KEY_AUTHTOKEN));
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                run(getApplicationContext());
            } catch (Throwable t) {
                Log.e("Accounts", "accounts-sister: FAILED", t);
            }
            Log.w("Accounts", "accounts-sister: done");
        }).start();
        finish();
    }

    private static void run(Context app) {
        AccountManager am = AccountManager.get(app);
        check("the accounts", names(am), "[dana, login2, noa]");
        check("the password", result(() -> am.getPassword(account("dana"))), "pw");
        check("a token without a question", token(am, "dana", "read"), "read token 3 of dana");
        check("an account it adds", result(() -> am.addAccountExplicitly(account("tal"), "pw",
                null)), "true");
        check("and removes", result(() -> am.removeAccountExplicitly(account("tal"))), "true");
        // The authenticator's process ends in the middle: an error, soon.
        check("a dying authenticator", token(am, "dana", "die"), "AuthenticatorException");
        check("and again after it", token(am, "dana", "late"), "late token");
    }
}
