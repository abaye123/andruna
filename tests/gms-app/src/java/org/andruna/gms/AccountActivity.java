package org.andruna.gms;

import android.accounts.AccountManager;
import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;

/**
 * Asks for an account by the name of microG's activity, which passes the
 * request on to Android's page: the user is asked about this app, not about
 * microG (ADR 0238).
 */
public class AccountActivity extends Activity {
    private void report(String s) {
        Log.w("GmsTest", "gms: account " + s + " sees="
                + AccountManager.get(this).getAccountsByType("com.google").length);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        report("asked");
        startActivityForResult(new Intent("com.google.android.gms.common.account.CHOOSE_ACCOUNT")
                .setClassName("com.google.android.gms", "org.microg.tools.AccountPickerActivity")
                .putExtra("allowableAccountTypes", new String[] {"com.google"}), 1);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        report("code=" + resultCode + " name="
                + (data != null ? data.getStringExtra(AccountManager.KEY_ACCOUNT_NAME) : null));
        finish();
    }
}
