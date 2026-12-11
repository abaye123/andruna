package org.andruna.notify;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** The service an action of the notification starts. */
public class ActionService extends Service {
    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        MainActivity.step("service " + intent.getAction());
        stopSelf(startId);
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
