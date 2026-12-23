package org.andruna.notify;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.os.Bundle;
import android.service.notification.StatusBarNotification;

/**
 * Posts a notification with a full-screen intent as a clock does when an
 * alarm rings (ADR 0237), and the same once more as an update; reports what
 * Android's client says of it. crates/andruna-sysd/tests/full_screen.rs
 * starts it before and after the user allowed it.
 */
public class RingActivity extends Activity {
    private static final int ID = 9;

    /** Notification.FLAG_FSI_REQUESTED_BUT_DENIED, which the SDK hides. */
    private static final int DENIED = 0x4000;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(
                new NotificationChannel("ring", "Ring", NotificationManager.IMPORTANCE_HIGH));
        nm.createNotificationChannel(
                new NotificationChannel("quiet", "Quiet", NotificationManager.IMPORTANCE_LOW));
        nm.cancelAll();
        nm.notify(ID + 1, ring("quiet", "quiet"));
        nm.notify(ID, ring("ring", "ring"));
        nm.notify(ID, ring("ring", "update"));
        boolean denied = false;
        for (StatusBarNotification n : nm.getActiveNotifications()) {
            denied |= (n.getNotification().flags & DENIED) != 0;
        }
        MainActivity.step("rang can=" + nm.canUseFullScreenIntent() + " denied=" + denied);
        finish();
    }

    private Notification ring(String channel, String by) {
        return new Notification.Builder(this, channel).setSmallIcon(R.drawable.glyph)
                .setContentTitle("Alarm " + by)
                .setFullScreenIntent(PendingIntent.getActivity(this, by.hashCode(),
                        new Intent(this, ThreadActivity.class).putExtra("by", by),
                        PendingIntent.FLAG_IMMUTABLE), true)
                .build();
    }
}
