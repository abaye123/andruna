package org.andruna.procplayer;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** A started service declared stopWithTask: closing the window stops it. */
public class WithTaskService extends Service {
    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        App.report("with-task started");
        return START_STICKY;
    }

    @Override
    public void onTaskRemoved(Intent root) {
        App.report("with-task told of the removed task");
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onDestroy() {
        App.report("with-task stopped");
    }
}
