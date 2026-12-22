package org.andruna.alarm;

import android.app.Activity;
import android.app.AlarmManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;

/**
 * Broadcasts and alarms through the system server (ADR 0104, 0105). On
 * start it registers a runtime receiver on the application context (it
 * outlives this headless activity), then:
 *
 * <ul>
 *   <li>sends an ordered broadcast to it with a result receiver, which
 *       reports the result the receiver set;</li>
 *   <li>sends an explicit broadcast to its manifest receiver
 *       ({@link PingReceiver});</li>
 *   <li>checks canScheduleExactAlarms and that an exact PendingIntent alarm
 *       without the permission is refused (the app targets API 36 and
 *       requests neither SCHEDULE_EXACT_ALARM nor USE_EXACT_ALARM);</li>
 *   <li>sets a 2 s inexact alarm whose PendingIntent broadcasts to the
 *       runtime receiver, and a 2 s exact listener alarm.</li>
 *   <li>sets an alarm 60 s ahead that must outlive sysd (ADR 0234): it
 *       broadcasts to {@link PingReceiver} with an extra.</li>
 * </ul>
 *
 * Each event is logged as a warning ("alarm-app: ..."), which sysd's log
 * keeps; crates/andruna-sysd/tests/alarm.rs reads it.
 */
public class MainActivity extends Activity {
    static final String TAG = "AlarmApp";
    static final String RING = "org.andruna.alarm.RING";
    static final String ORDERED = "org.andruna.alarm.ORDERED";

    static void report(String what) {
        String line = "alarm-app: " + what + " at " + SystemClock.elapsedRealtime() + " ms";
        // At warning level: sysd's log keeps an app's warnings by default
        // (System.out goes to the log at info level).
        Log.w(TAG, line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Context app = getApplicationContext();
        BroadcastReceiver receiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                if (ORDERED.equals(i.getAction())) {
                    report("ordered received");
                    setResultCode(7);
                    setResultData("seven");
                } else if (RING.equals(i.getAction())) {
                    report("alarm received count="
                            + i.getIntExtra(Intent.EXTRA_ALARM_COUNT, -1));
                }
            }
        };
        IntentFilter f = new IntentFilter();
        f.addAction(RING);
        f.addAction(ORDERED);
        app.registerReceiver(receiver, f, Context.RECEIVER_NOT_EXPORTED);
        report("registered");

        app.sendOrderedBroadcast(new Intent(ORDERED).setPackage(getPackageName()), null,
                new BroadcastReceiver() {
                    @Override
                    public void onReceive(Context c, Intent i) {
                        report("ordered result " + getResultCode() + " " + getResultData());
                    }
                }, null, 0, null, null);
        app.sendBroadcast(new Intent(app, PingReceiver.class));

        AlarmManager am = app.getSystemService(AlarmManager.class);
        report("canScheduleExactAlarms " + am.canScheduleExactAlarms());
        // Mutable, so the alarm service's fill-in (EXTRA_ALARM_COUNT)
        // reaches the receiver; an immutable one gets the stored intent only.
        PendingIntent ring = PendingIntent.getBroadcast(app, 1,
                new Intent(RING).setPackage(getPackageName()), PendingIntent.FLAG_MUTABLE);
        try {
            am.setExact(AlarmManager.ELAPSED_REALTIME, SystemClock.elapsedRealtime() + 2000,
                    ring);
            report("exact alarm accepted");
        } catch (SecurityException e) {
            report("exact alarm refused");
        }
        am.set(AlarmManager.ELAPSED_REALTIME, SystemClock.elapsedRealtime() + 2000, ring);
        am.setExact(AlarmManager.ELAPSED_REALTIME, SystemClock.elapsedRealtime() + 2000,
                "listener", () -> report("listener alarm"), new Handler(Looper.getMainLooper()));
        am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, System.currentTimeMillis() + 60_000,
                PendingIntent.getBroadcast(app, 2, new Intent(app, PingReceiver.class)
                        .setAction(PingReceiver.KEPT).putExtra("text", "hello"),
                        PendingIntent.FLAG_IMMUTABLE));
        report("alarms set");
        finish();
    }
}
