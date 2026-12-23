package org.andruna.accounts.owner;

import android.accounts.AbstractAccountAuthenticator;
import android.accounts.Account;
import android.accounts.AccountAuthenticatorResponse;
import android.accounts.AccountManager;
import android.app.Service;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Process;

import java.util.concurrent.atomic.AtomicInteger;

/** The authenticator of the accounts of type org.andruna.example. */
public class AuthService extends Service {
    static final AtomicInteger sTokens = new AtomicInteger();

    @Override
    public IBinder onBind(Intent intent) {
        return new Authenticator(this).getIBinder();
    }

    private static final class Authenticator extends AbstractAccountAuthenticator {
        private final Context mContext;

        Authenticator(Context context) {
            super(context);
            mContext = context;
        }

        private static Bundle bool(boolean v) {
            Bundle b = new Bundle();
            b.putBoolean(AccountManager.KEY_BOOLEAN_RESULT, v);
            return b;
        }

        private static Bundle named(String name) {
            Bundle b = new Bundle();
            b.putString(AccountManager.KEY_ACCOUNT_NAME, name);
            b.putString(AccountManager.KEY_ACCOUNT_TYPE, MainActivity.TYPE);
            return b;
        }

        @Override
        public Bundle addAccount(AccountAuthenticatorResponse response, String accountType,
                String authTokenType, String[] requiredFeatures, Bundle options) {
            String name = options.getString("silent");
            if (name != null) {
                AccountManager.get(mContext).addAccountExplicitly(
                        new Account(name, accountType), "pw", null);
                Bundle b = named(name);
                b.putString("caller", options.getString(AccountManager.KEY_ANDROID_PACKAGE_NAME)
                        + " " + options.getInt(AccountManager.KEY_CALLER_UID));
                return b;
            }
            Bundle b = new Bundle();
            b.putParcelable(AccountManager.KEY_INTENT,
                    new Intent(mContext, LoginActivity.class).putExtra(
                            AccountManager.KEY_ACCOUNT_AUTHENTICATOR_RESPONSE, response));
            return b;
        }

        @Override
        public Bundle getAuthToken(AccountAuthenticatorResponse response, Account account,
                String authTokenType, Bundle options) {
            Bundle b = named(account.name);
            switch (authTokenType) {
                case "die":
                    Process.killProcess(Process.myPid());
                    return null;
                case "evil":
                    // To another app, for the caller to start.
                    b.putParcelable(AccountManager.KEY_INTENT, new Intent().setComponent(
                            new ComponentName("org.andruna.accounts.stranger",
                                    "org.andruna.accounts.stranger.MainActivity")));
                    return b;
                case "error":
                    b.putInt(AccountManager.KEY_ERROR_CODE,
                            AccountManager.ERROR_CODE_NETWORK_ERROR);
                    b.putString(AccountManager.KEY_ERROR_MESSAGE, "no server");
                    return b;
                case "late":
                    b.putString(AccountManager.KEY_AUTHTOKEN, "late token");
                    new Thread(() -> {
                        response.onRequestContinued();
                        try {
                            Thread.sleep(300);
                        } catch (InterruptedException e) {
                            return;
                        }
                        response.onResult(b);
                    }).start();
                    return null;
                default:
                    b.putString(AccountManager.KEY_AUTHTOKEN, authTokenType + " token "
                            + sTokens.incrementAndGet() + " of " + account.name);
                    return b;
            }
        }

        @Override
        public Bundle hasFeatures(AccountAuthenticatorResponse response, Account account,
                String[] features) {
            return bool(features.length == 1 && features[0].equals("paid")
                    && account.name.equals("dana"));
        }

        @Override
        public Bundle confirmCredentials(AccountAuthenticatorResponse response, Account account,
                Bundle options) {
            return bool("pw".equals(options.getString(AccountManager.KEY_PASSWORD)));
        }

        @Override
        public Bundle updateCredentials(AccountAuthenticatorResponse response, Account account,
                String authTokenType, Bundle options) {
            return named(account.name);
        }

        @Override
        public Bundle editProperties(AccountAuthenticatorResponse response, String accountType) {
            return bool(true);
        }

        @Override
        public String getAuthTokenLabel(String authTokenType) {
            return authTokenType;
        }

        @Override
        public Bundle getAccountRemovalAllowed(AccountAuthenticatorResponse response,
                Account account) {
            return bool(!account.name.equals("dana"));
        }
    }
}
