package org.andruna.accounts.owner;

import android.accounts.Account;
import android.accounts.AccountAuthenticatorResponse;
import android.accounts.AccountManager;
import android.app.Activity;
import android.os.Bundle;

/** The sign-in screen, whose user signs in at once. */
public class LoginActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        AccountAuthenticatorResponse r = getIntent().getParcelableExtra(
                AccountManager.KEY_ACCOUNT_AUTHENTICATOR_RESPONSE);
        AccountManager.get(this).addAccountExplicitly(
                new Account("login", MainActivity.TYPE), "pw", null);
        Bundle b = new Bundle();
        b.putString(AccountManager.KEY_ACCOUNT_NAME, "login");
        b.putString(AccountManager.KEY_ACCOUNT_TYPE, MainActivity.TYPE);
        r.onResult(b);
        finish();
    }
}
