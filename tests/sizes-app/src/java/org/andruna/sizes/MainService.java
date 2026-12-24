package org.andruna.sizes;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** Keeps the main process, with or without a window. */
public class MainService extends Service {
    @Override
    public int onStartCommand(Intent i, int flags, int id) {
        App.foreground(this);
        App.report("service runs");
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
