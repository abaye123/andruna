package org.andruna.accounts.owner;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.util.Log;

import android.accounts.AuthenticatorDescription;
import android.content.ContentResolver;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;

import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.Arrays;
import java.util.TreeSet;
import java.util.concurrent.TimeUnit;

/**
 * The authenticator's app, for crates/andruna-sysd/tests/accounts_app.rs:
 * what it may do with accounts of its type, through its authenticator, and
 * the sync of one.
 * Each check is logged as a warning: "accounts-owner: ok ..." or "accounts-owner: FAILED ...".
 */
public class MainActivity extends Activity {
    static final String TYPE = "org.andruna.example";
    static final String DATA = "org.andruna.example.data";

    static void check(String what, Object got, Object want) {
        Log.w("Accounts", "accounts-owner: " + (want.equals(got) ? "ok " + what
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
        Activity me = this;
        new Thread(() -> {
            try {
                run(getApplicationContext(), me);
            } catch (Throwable t) {
                Log.e("Accounts", "accounts-owner: FAILED", t);
            }
            Log.w("Accounts", "accounts-owner: done");
            me.finish();
        }).start();
    }

    /** Adds the same account on two threads at once; how many said it is new. */
    private static int addTwice(AccountManager am, String name) throws Exception {
        AtomicInteger added = new AtomicInteger();
        Thread[] ts = new Thread[2];
        for (int i = 0; i < ts.length; i++) {
            ts[i] = new Thread(() -> {
                if (am.addAccountExplicitly(account(name), "pw", null)) {
                    added.incrementAndGet();
                }
            });
            ts[i].start();
        }
        for (Thread t : ts) {
            t.join();
        }
        return added.get();
    }

    private static void run(Context app, Activity activity) throws Exception {
        AccountManager am = AccountManager.get(app);
        if (am.getAccountsByType(TYPE).length > 0) {
            check("later accounts", names(am), "[dana, login2, noa]");
            check("later password", am.getPassword(account("dana")), "pw");
            check("later automatic sync",
                    ContentResolver.getSyncAutomatically(account("dana"), DATA), true);
            check("later periodic sync",
                    ContentResolver.getPeriodicSyncs(account("dana"), DATA).size(), 2);
            Log.w("Accounts", "accounts-owner: later done");
            return;
        }
        String types = "";
        for (AuthenticatorDescription d : am.getAuthenticatorTypes()) {
            if (d.type.equals(TYPE)) {
                types += d.packageName + " " + app.getPackageManager()
                        .getResourcesForApplication(d.packageName).getString(d.labelId);
            }
        }
        check("the type's authenticator", types, app.getPackageName() + " Example account");

        BlockingQueue<String> updates = new LinkedBlockingQueue<>();
        am.addOnAccountsUpdatedListener(a -> updates.add("updated"),
                new Handler(Looper.getMainLooper()), false);
        check("no account at first", names(am), "[]");
        Bundle data = new Bundle();
        data.putString("id", "7");
        check("added", am.addAccountExplicitly(account("dana"), "pw", data), true);
        check("added again", am.addAccountExplicitly(account("dana"), "other", null), false);
        check("added twice at once", addTwice(am, "noa"), 1);
        check("the accounts", names(am), "[dana, noa]");
        check("the password", am.getPassword(account("dana")), "pw");
        check("the user data", am.getUserData(account("dana"), "id"), "7");
        check("the listener hears", updates.poll(20, TimeUnit.SECONDS), "updated");

        // Through the authenticator.
        Bundle silent = new Bundle();
        silent.putString("silent", "rut");
        // The caller is who it is, whatever it says.
        silent.putString(AccountManager.KEY_ANDROID_PACKAGE_NAME, "com.example.other");
        Bundle r = get(am.addAccount(TYPE, null, null, silent, null, null, null));
        check("addAccount", r.getString(AccountManager.KEY_ACCOUNT_NAME), "rut");
        check("addAccount's caller", r.getString("caller"),
                app.getPackageName() + " " + Process.myUid());
        r = get(am.addAccount(TYPE, null, null, null, activity, null, null));
        check("addAccount with a screen", r.getString(AccountManager.KEY_ACCOUNT_NAME), "login");
        check("the accounts after it", names(am), "[dana, login, noa, rut]");
        check("addAccount of a type nobody has",
                result(() -> get(am.addAccount("org.andruna.none", null, null, null, null, null,
                        null))), "AuthenticatorException");

        check("a token", token(am, "dana", "read"), "read token 1 of dana");
        check("the same token from the cache", token(am, "dana", "read"),
                "read token 1 of dana");
        check("another account's token", token(am, "noa", "read"), "read token 2 of noa");
        am.invalidateAuthToken(TYPE, "read token 1 of dana");
        check("a new token after invalidating", token(am, "dana", "read"),
                "read token 3 of dana");
        check("a token that comes later", token(am, "dana", "late"), "late token");
        check("the authenticator's error", token(am, "dana", "error"), "IOException");
        check("an intent to another app", token(am, "dana", "evil"), "AuthenticatorException");

        check("a feature it has", am.hasFeatures(account("dana"), new String[] {"paid"}, null,
                null).getResult(60, TimeUnit.SECONDS), true);
        check("a feature it has not", am.hasFeatures(account("noa"), new String[] {"paid"}, null,
                null).getResult(60, TimeUnit.SECONDS), false);
        check("the accounts with the feature", Arrays.toString(am.getAccountsByTypeAndFeatures(
                TYPE, new String[] {"paid"}, null, null).getResult(60, TimeUnit.SECONDS)),
                Arrays.toString(new Account[] {account("dana")}));
        Bundle pw = new Bundle();
        pw.putString(AccountManager.KEY_PASSWORD, "pw");
        check("confirmCredentials", get(am.confirmCredentials(account("dana"), pw, null, null,
                null)).getBoolean(AccountManager.KEY_BOOLEAN_RESULT), true);
        check("updateCredentials", get(am.updateCredentials(account("dana"), "read", null, null,
                null, null)).getString(AccountManager.KEY_ACCOUNT_NAME), "dana");

        check("removal the authenticator refuses", get(am.removeAccount(account("dana"), null,
                null, null)).getBoolean(AccountManager.KEY_BOOLEAN_RESULT), false);
        check("removal", get(am.removeAccount(account("rut"), null, null, null))
                .getBoolean(AccountManager.KEY_BOOLEAN_RESULT), true);
        check("rename", am.renameAccount(account("login"), "login2", null, null)
                .getResult(60, TimeUnit.SECONDS).name, "login2");
        check("the previous name", am.getPreviousName(account("login2")), "login");
        check("the accounts at the end", names(am), "[dana, login2, noa]");

        String stranger = "org.andruna.accounts.stranger";
        check("the stranger's visibility", am.getAccountVisibility(account("noa"), stranger),
                AccountManager.VISIBILITY_USER_MANAGED_NOT_VISIBLE);
        check("shown to the stranger", am.setAccountVisibility(account("noa"), stranger,
                AccountManager.VISIBILITY_VISIBLE), true);
        check("the visibility kept", am.getAccountVisibility(account("noa"), stranger),
                AccountManager.VISIBILITY_VISIBLE);
        check("what the stranger sees", am.getAccountsAndVisibilityForPackage(stranger, TYPE)
                .get(account("noa")), AccountManager.VISIBILITY_VISIBLE);

        sync();
    }

    private static void sync() throws Exception {
        Account dana = account("dana");
        ContentResolver.setIsSyncable(dana, DATA, 1);
        check("syncable", ContentResolver.getIsSyncable(dana, DATA), 1);
        check("not automatically at first", ContentResolver.getSyncAutomatically(dana, DATA),
                false);
        Bundle manual = new Bundle();
        manual.putBoolean(ContentResolver.SYNC_EXTRAS_MANUAL, true);
        manual.putInt("n", 5);
        ContentResolver.requestSync(dana, DATA, manual);
        check("a sync the app asks for", SyncService.sSynced.poll(60, TimeUnit.SECONDS),
                "dana 5 " + DATA);
        ContentResolver.setSyncAutomatically(dana, DATA, true);
        check("a sync when it is turned on", SyncService.sSynced.poll(60, TimeUnit.SECONDS),
                "dana 0 " + DATA);
        long end = System.currentTimeMillis() + 20_000;
        while (ContentResolver.isSyncActive(dana, DATA) && System.currentTimeMillis() < end) {
            Thread.sleep(100);
        }
        check("its end", ContentResolver.isSyncActive(dana, DATA), false);
        check("none waits", ContentResolver.isSyncPending(dana, DATA), false);
        Bundle n = new Bundle();
        n.putInt("n", 9);
        ContentResolver.addPeriodicSync(dana, DATA, n, 60);
        ContentResolver.addPeriodicSync(dana, DATA, n, 3600);
        check("one periodic sync", ContentResolver.getPeriodicSyncs(dana, DATA).size(), 1);
        check("its period", ContentResolver.getPeriodicSyncs(dana, DATA).get(0).period, 3600L);
        check("its extras",
                ContentResolver.getPeriodicSyncs(dana, DATA).get(0).extras.getInt("n"), 9);
        // More bytes than a short string of Java's streams has; kept all the same.
        Bundle big = new Bundle();
        big.putString("s", "\u20ac".repeat(22_000));
        ContentResolver.addPeriodicSync(dana, DATA, big, 3600);
        check("a periodic sync with long extras",
                ContentResolver.getPeriodicSyncs(dana, DATA).size(), 2);
    }
}
