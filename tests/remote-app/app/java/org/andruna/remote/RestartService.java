package org.andruna.remote;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;
import android.os.Process;

/** {@link RestartPage}'s way, from a service. */
public class RestartService extends Service {
    @Override
    public int onStartCommand(Intent i, int flags, int startId) {
        App.report("restarts " + i.getIntExtra("main", 0));
        Process.killProcess(i.getIntExtra("main", 0));
        startActivity(RestartPage.fresh(this));
        stopSelf();
        Runtime.getRuntime().exit(0);
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
