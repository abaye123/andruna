package org.andruna.procplayer;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/** A foreground service that counts five times a second, as a player plays. */
public class PlayerService extends Service {
    static int sCount;

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private final Runnable mTick = new Runnable() {
        @Override
        public void run() {
            sCount++;
            mHandler.postDelayed(this, 200);
        }
    };

    @Override
    public void onCreate() {
        sCount = 0;
        mHandler.post(mTick);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel("play", "Play", NotificationManager.IMPORTANCE_LOW));
        startForeground(1, new Notification.Builder(this, "play")
                .setSmallIcon(android.R.drawable.ic_media_play)
                .setContentTitle("Playing").build(),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        App.report("plays, type " + getForegroundServiceType());
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onDestroy() {
        mHandler.removeCallbacks(mTick);
        App.report("stopped");
    }
}
