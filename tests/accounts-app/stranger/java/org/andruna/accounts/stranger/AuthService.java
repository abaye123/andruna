package org.andruna.accounts.stranger;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;
import android.util.Log;

/** Declares the type another app has: it must never be bound for it. */
public class AuthService extends Service {
    @Override
    public IBinder onBind(Intent intent) {
        Log.w("Accounts", "accounts-stranger: FAILED its authenticator was bound");
        return null;
    }
}
