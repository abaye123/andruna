package org.andruna.accounts.stranger;

import android.accounts.Account;
import android.app.Service;
import android.content.AbstractThreadedSyncAdapter;
import android.content.ContentProviderClient;
import android.content.Intent;
import android.content.SyncResult;
import android.os.Bundle;
import android.os.IBinder;
import android.util.Log;

import java.util.concurrent.CountDownLatch;

/** Declares the authority another app has: it hears of the accounts it sees only. */
public class SyncService extends Service {
    /** Not null: what is bound is no sync adapter but a binder of the system. */
    static volatile CountDownLatch sBound;

    @Override
    public IBinder onBind(Intent intent) {
        CountDownLatch bound = sBound;
        if (bound != null) {
            bound.countDown();
            try {
                return MainActivity.systemBinder();
            } catch (Exception e) {
                Log.e("Accounts", "accounts-stranger: FAILED", e);
            }
        }
        return new AbstractThreadedSyncAdapter(getApplicationContext(), true) {
            @Override
            public void onPerformSync(Account account, Bundle extras, String authority,
                    ContentProviderClient provider, SyncResult result) {
                if (!account.name.equals("noa")) {
                    Log.w("Accounts", "accounts-stranger: FAILED it synced " + account.name);
                }
            }
        }.getSyncAdapterBinder();
    }
}
