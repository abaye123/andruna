package org.andruna.inuse;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** A foreground service of the type its start names. */
public class Recorder extends Service {
    static final String TYPE = "type";

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        int type = intent.getIntExtra(TYPE, 0);
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel("c", "c", NotificationManager.IMPORTANCE_LOW));
        Notification n = new Notification.Builder(this, "c")
                .setSmallIcon(android.R.drawable.ic_btn_speak_now).build();
        try {
            startForeground(1, n, type);
            MainActivity.say("service " + type);
        } catch (SecurityException e) {
            MainActivity.say("service " + type + " refused");
            // Of a type it may have, so that the start is answered.
            startForeground(1, n,
                    android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
