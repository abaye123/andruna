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

/** Declares the authority another app has: it hears of the accounts it sees only. */
public class SyncService extends Service {
    @Override
    public IBinder onBind(Intent intent) {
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
