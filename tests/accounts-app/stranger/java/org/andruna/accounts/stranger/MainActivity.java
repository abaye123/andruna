package org.andruna.accounts.stranger;

import android.accounts.Account;
import android.accounts.AccountAuthenticatorResponse;
import android.accounts.AccountManager;
import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.util.Log;
import android.content.ContentResolver;
import android.content.Intent;

import java.util.Arrays;
import java.util.TreeSet;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * An app with another certificate that declares the same account type, for
 * crates/andruna-sysd/tests/accounts_app.rs: it sees the one account it was
 * shown, gets a token the user allows, and nothing else.
 * Each check is logged as a warning: "accounts-stranger: ok ..." or "accounts-stranger: FAILED ...".
 */
public class MainActivity extends Activity {
    static final String TYPE = "org.andruna.example";
    static final String DATA = "org.andruna.example.data";
    static final java.util.concurrent.BlockingQueue<MainActivity> sMe =
            new java.util.concurrent.LinkedBlockingQueue<>();

    static void check(String what, Object got, Object want) {
        Log.w("Accounts", "accounts-stranger: " + (want.equals(got) ? "ok " + what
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
        sMe.add(this);
        new Thread(() -> {
            try {
                run(getApplicationContext());
            } catch (Throwable t) {
                Log.e("Accounts", "accounts-stranger: FAILED", t);
            }
            Log.w("Accounts", "accounts-stranger: done");
            finish();
        }).start();
    }

    private static void run(Context app) throws Exception {
        AccountManager am = AccountManager.get(app);
        if (app.getSharedPreferences("s", 0).getBoolean("later", false)) {
            // The authenticator's app is gone; this app's type is its own now.
            check("later accounts", names(am), "[]");
            check("later password", result(() -> am.getPassword(account("noa"))),
                    "null");
            wrongBinders(app, am);
            Log.w("Accounts", "accounts-stranger: later done");
            return;
        }
        app.getSharedPreferences("s", 0).edit().putBoolean("later", true).commit();
        check("the accounts", names(am), "[noa]");
        check("the password", result(() -> am.getPassword(account("noa"))), "SecurityException");
        check("adding one", result(() -> am.addAccountExplicitly(account("eve"), "pw", null)),
                "SecurityException");
        check("removing one", result(() -> am.removeAccountExplicitly(account("noa"))),
                "SecurityException");
        check("showing itself one", result(() -> am.setAccountVisibility(account("dana"),
                app.getPackageName(), AccountManager.VISIBILITY_VISIBLE)), "SecurityException");
        check("syncing one it does not see", ContentResolver.getIsSyncable(account("dana"),
                DATA), 0);
        ContentResolver.setIsSyncable(account("dana"), DATA, 0);
        ContentResolver.cancelSync(account("dana"), DATA);

        // The user allows the first, and not the second.
        Bundle b = get(am.getAuthToken(account("noa"), "read", null, false, null, null));
        Intent ask = b.getParcelable(AccountManager.KEY_INTENT);
        check("a token needs the user", ask != null
                && b.getString(AccountManager.KEY_AUTHTOKEN) == null, true);
        check("a token the user allows", ask(am, "read"), "read token 2 of noa");
        check("it is not asked again", token(am, "noa", "read"), "read token 2 of noa");
        check("a token the user refuses", ask(am, "write"), "OperationCanceledException");
        check("of an account it does not see", token(am, "dana", "read"),
                "AuthenticatorException");
    }

    /**
     * Gives the system one of its own binders where it expects one of this
     * app's: the calls fail, and the system goes on.
     */
    private static void wrongBinders(Context app, AccountManager am) throws Exception {
        IBinder own = systemBinder();
        check("a binder of the system", own != null, true);
        Parcel p = Parcel.obtain();
        p.writeStrongBinder(own);
        p.setDataPosition(0);
        AccountAuthenticatorResponse response =
                AccountAuthenticatorResponse.CREATOR.createFromParcel(p);
        p.recycle();
        MainActivity a = sMe.poll(30, TimeUnit.SECONDS);
        sMe.add(a);
        a.startActivity(new Intent().setClassName("android",
                "android.accounts.GrantCredentialsPermissionActivity")
                .putExtra("response", response));

        // Its sync adapter is such a binder too (SyncService).
        SyncService.sBound = new CountDownLatch(1);
        check("an account of its own", am.addAccountExplicitly(account("eve"), "pw", null), true);
        check("its adapter is bound", SyncService.sBound.await(60, TimeUnit.SECONDS), true);
        Thread.sleep(3000);
        check("the system goes on", names(am), "[eve]");
        check("the same system", systemBinder() == own && own.pingBinder(), true);
        check("removing its own", am.removeAccountExplicitly(account("eve")), true);
    }

    /** The account manager's binder, as any app can get it. */
    static IBinder systemBinder() throws Exception {
        return (IBinder) Class.forName("android.os.ServiceManager")
                .getMethod("getService", String.class).invoke(null, "account");
    }

    /** getAuthToken with a screen, which AccountManager starts. */
    private static String ask(AccountManager am, String type) throws Exception {
        MainActivity a = sMe.poll(30, TimeUnit.SECONDS);
        sMe.add(a);
        return result(() -> get(am.getAuthToken(account("noa"), type, null, a, null, null))
                .getString(AccountManager.KEY_AUTHTOKEN));
    }
}
