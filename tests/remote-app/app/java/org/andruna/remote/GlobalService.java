package org.andruna.remote;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** A service in the process {@code org.andruna.common}. */
public class GlobalService extends Service {
    @Override
    public int onStartCommand(Intent i, int flags, int startId) {
        App.report("global start " + (i != null ? i.getAction() : "none"));
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
