package org.andruna.procplayer;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/**
 * A foreground service with a media session that counts five times a second,
 * as a player plays. It reports onTaskRemoved and plays on.
 */
public class PlayerService extends Service {
    static int sCount;

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private MediaSession mSession;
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
        mSession = new MediaSession(this, "player");
        mSession.setMetadata(new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, "Counting").build());
        mSession.setPlaybackState(new PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PAUSE)
                .setState(PlaybackState.STATE_PLAYING, 0, 1f).build());
        mSession.setActive(true);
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
    public void onTaskRemoved(Intent root) {
        App.report("task removed " + (root != null && root.getComponent() != null
                ? root.getComponent().getShortClassName() : "-"));
    }

    @Override
    public void onDestroy() {
        mHandler.removeCallbacks(mTick);
        mSession.release();
        App.report("stopped");
    }
}
