package org.andruna.notify;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.drawable.Icon;
import android.media.session.MediaSession;
import android.os.Bundle;
import android.util.Log;

/**
 * Posts notifications the way apps do (ADR 0096, 0200): one with a small
 * icon made from PNG data, long text and a content intent that opens
 * {@link ThreadActivity}; one with a vector icon from the resources and a
 * progress bar; one with a picture and a large icon behind a content
 * address; and an ongoing one. Started again after a restart of the system
 * server, it reports what is left of its channels and cancels the first
 * notification; with its notifications off it posts one more and media
 * controls. crates/andruna-sysd/tests/notification.rs checks what sysd
 * publishes. The activity shows no window (Theme.NoDisplay) and finishes.
 */
public class MainActivity extends Activity {
    private static final String TAG = "NotifyTest";

    /** A 1 by 1 PNG (a red pixel). */
    static final byte[] PNG = {
        (byte) 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00,
        (byte) 0x90, 0x77, 0x53, (byte) 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54,
        0x08, (byte) 0xd7, 0x63, (byte) 0xf8, (byte) 0xcf, (byte) 0xc0, 0x00, 0x00, 0x03, 0x01,
        0x01, 0x00, 0x18, (byte) 0xdd, (byte) 0x8d, (byte) 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, (byte) 0xae, 0x42, 0x60, (byte) 0x82,
    };

    static void step(String line) {
        Log.w(TAG, "notify: " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (new java.io.File(getFilesDir(), "posted").exists()) {
            again(nm);
            return;
        }
        nm.createNotificationChannel(
                new NotificationChannel("messages", "Messages", NotificationManager.IMPORTANCE_HIGH));
        step("enabled " + nm.areNotificationsEnabled() + ", channels "
                + nm.getNotificationChannels().size());
        PendingIntent open = PendingIntent.getActivity(this, 0,
                new Intent(this, ThreadActivity.class), PendingIntent.FLAG_IMMUTABLE);
        step("content intent " + (open != null));
        Notification n = new Notification.Builder(this, "messages")
                .setSmallIcon(Icon.createWithData(PNG, 0, PNG.length))
                .setContentTitle("Hello")
                .setContentText("From Andruna")
                .setStyle(new Notification.BigTextStyle().bigText("From Andruna, all of it"))
                .setContentIntent(open)
                .build();
        nm.notify("chat", 42, n);
        step("posted, active " + nm.getActiveNotifications().length);
        more(nm);
        nm.setNotificationDelegate("org.andruna.not.installed");
        step("delegate " + nm.getNotificationDelegate());
        nm.setNotificationDelegate(getPackageName());
        step("delegate " + nm.getNotificationDelegate());
        try {
            new java.io.File(getFilesDir(), "posted").createNewFile();
        } catch (java.io.IOException e) {
            step("failed: " + e);
        }
        step("ready");
    }

    private void more(NotificationManager nm) {
        nm.createNotificationChannel(
                new NotificationChannel("downloads", "Downloads", NotificationManager.IMPORTANCE_LOW));
        nm.notify(2, new Notification.Builder(this, "downloads")
                .setSmallIcon(R.drawable.glyph)
                .setColor(0xFF0055AA)
                .setContentTitle("Copying")
                .setContentText("3 of 7")
                .setSubText("Files")
                .setProgress(1000, 425, false)
                .setOnlyAlertOnce(true)
                .build());
        Bitmap picture = Bitmap.createBitmap(800, 400, Bitmap.Config.ARGB_8888);
        picture.eraseColor(0xFFFF8800);
        nm.notify(3, new Notification.Builder(this, "messages")
                .setSmallIcon(R.drawable.glyph)
                .setLargeIcon(Icon.createWithContentUri("content://org.andruna.notify.icons/green"))
                .setContentTitle("Photo")
                .setStyle(new Notification.BigPictureStyle().bigPicture(picture))
                .build());
        nm.notify(5, new Notification.Builder(this, "downloads")
                .setSmallIcon(R.drawable.glyph)
                .setContentTitle("Working")
                .setOngoing(true)
                .setProgress(0, 0, true)
                .build());
    }

    /** After a restart of the system server. */
    private void again(NotificationManager nm) {
        NotificationChannel messages = nm.getNotificationChannel("messages");
        step("again: channels " + nm.getNotificationChannels().size() + ", messages "
                + (messages == null ? "gone" : messages.getName() + " " + messages.getImportance())
                + ", active " + nm.getActiveNotifications().length + ", delegate "
                + nm.getNotificationDelegate());
        // As Android: an app can lower a channel's importance, not raise it.
        nm.createNotificationChannel(
                new NotificationChannel("messages", "Chat", NotificationManager.IMPORTANCE_DEFAULT));
        nm.createNotificationChannel(
                new NotificationChannel("messages", "Chat", NotificationManager.IMPORTANCE_HIGH));
        messages = nm.getNotificationChannel("messages");
        step("again: now " + messages.getName() + " " + messages.getImportance());
        nm.cancel("chat", 42);
        if (!nm.areNotificationsEnabled()) {
            off(nm);
        }
        step("ready");
    }

    /** The user turned the notifications off: the media controls are shown. */
    private void off(NotificationManager nm) {
        Notification.Builder plain = new Notification.Builder(this, "messages")
                .setSmallIcon(R.drawable.glyph).setContentTitle("Not shown");
        nm.notify(8, plain.build());
        sSession = new MediaSession(this, "notify");
        nm.notify(9, new Notification.Builder(this, "messages")
                .setSmallIcon(R.drawable.glyph)
                .setContentTitle("Playing")
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(sSession.getSessionToken()))
                .build());
        step("off: active " + nm.getActiveNotifications().length);
    }

    private static MediaSession sSession;

    @Override
    protected void onResume() {
        super.onResume();
        finish();
    }
}
