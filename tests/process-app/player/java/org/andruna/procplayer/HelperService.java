package org.andruna.procplayer;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** A service that says it was started and stops itself. */
public class HelperService extends Service {
    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        App.report("helper started");
        stopSelf(startId);
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
