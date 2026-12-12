package org.andruna.location;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.util.Log;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicReference;

/**
 * A location foreground service started as a common background tracking
 * plugin starts its own: in a {@link CompletableFuture} stage on the main
 * thread it asks the {@code gps} provider for updates (catching only
 * SecurityException) and only then calls {@code startForeground}. Where
 * {@code gps} does not exist the request throws IllegalArgumentException,
 * the future swallows it, {@code startForeground} is never called and the
 * app ends with ForegroundServiceDidNotStartInTimeException (ADR 0210).
 * Reports "fgs foreground" once it is in the foreground, then the first
 * {@code gps} update ("fgs update ...", within {@link #WAIT_MS}), and stops.
 */
public class TrackerService extends Service {
    static final long WAIT_MS = 20_000;
    /** Counted down when the service stopped. */
    static volatile CountDownLatch sDone;
    static volatile String sResult;

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private LocationManager mLm;
    private final AtomicReference<Location> mFirst = new AtomicReference<>();
    private final LocationListener mListener = loc -> {
        if (mFirst.compareAndSet(null, loc)) {
            finish("update " + MainActivity.describe(loc));
        }
    };

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        mLm = getSystemService(LocationManager.class);
        CompletableFuture.completedFuture(null).thenAccept(x -> {
            try {
                mLm.requestLocationUpdates(LocationManager.GPS_PROVIDER, 1000, 0, mListener,
                        Looper.getMainLooper());
            } catch (SecurityException e) {
                Log.w(MainActivity.TAG, "tracker: no permission");
            }
            getSystemService(NotificationManager.class).createNotificationChannel(
                    new NotificationChannel("track", "Tracking",
                            NotificationManager.IMPORTANCE_LOW));
            startForeground(28, new Notification.Builder(this, "track")
                    .setSmallIcon(android.R.drawable.ic_menu_mylocation)
                    .setContentTitle("Tracking").build(),
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION);
            sResult = "foreground type " + getForegroundServiceType();
            mHandler.postDelayed(() -> finish("update none"), WAIT_MS);
        });
        return START_NOT_STICKY;
    }

    private void finish(String what) {
        if (sDone == null || sDone.getCount() == 0) {
            return;
        }
        String r = sResult == null ? "not foreground" : sResult;
        sResult = r + "; " + what;
        mLm.removeUpdates(mListener);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
        sDone.countDown();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
