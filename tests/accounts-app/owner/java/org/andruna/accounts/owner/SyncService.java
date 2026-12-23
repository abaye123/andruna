package org.andruna.accounts.owner;

import android.accounts.Account;
import android.app.Service;
import android.content.AbstractThreadedSyncAdapter;
import android.content.ContentProviderClient;
import android.content.Context;
import android.content.Intent;
import android.content.SyncResult;
import android.os.Bundle;
import android.os.IBinder;

import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;

/** Syncs org.andruna.example.data. */
public class SyncService extends Service {
    /** What was synced: the account, and the extra "n". */
    static final BlockingQueue<String> sSynced = new LinkedBlockingQueue<>();

    private static final class Adapter extends AbstractThreadedSyncAdapter {
        Adapter(Context context) {
            super(context, true);
        }

        @Override
        public void onPerformSync(Account account, Bundle extras, String authority,
                ContentProviderClient provider, SyncResult result) {
            sSynced.add(account.name + " " + extras.getInt("n") + " " + authority);
            result.stats.numUpdates++;
        }
    }

    private static Adapter sAdapter;

    @Override
    public IBinder onBind(Intent intent) {
        synchronized (SyncService.class) {
            if (sAdapter == null) {
                sAdapter = new Adapter(getApplicationContext());
            }
            return sAdapter.getSyncAdapterBinder();
        }
    }
}
