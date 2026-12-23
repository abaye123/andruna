package org.andruna.notify;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.RemoteInput;
import android.content.Context;
import android.content.Intent;
import android.graphics.drawable.Icon;
import android.os.Bundle;

/**
 * Posts a notification with actions (ADR 0207) and finishes: a reply, an
 * activity, a service, more than are shown, and a suggested one that needs
 * an unlocked device. crates/andruna-sysd/tests/notification_actions.rs
 * presses them.
 */
public class ActionsActivity extends Activity {
    static final int ID = 7;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(
                new NotificationChannel("actions", "Actions", NotificationManager.IMPORTANCE_LOW));
        RemoteInput choices = new RemoteInput.Builder("choice").setLabel("Choice")
                .setAllowFreeFormInput(false).setChoices(new CharSequence[] {"yes", "no"}).build();
        RemoteInput text = new RemoteInput.Builder("text").setLabel("Message Dana").build();
        Intent reply = new Intent("reply").setClass(this, ActionReceiver.class);
        nm.notify("chat", ID, builder(this, "Dana")
                .setContentIntent(PendingIntent.getActivity(this, 5,
                        new Intent(this, ThreadActivity.class).putExtra("by", "content"),
                        PendingIntent.FLAG_IMMUTABLE))
                .setAutoCancel(true)
                .addAction(new Notification.Action.Builder((Icon) null, "Reply",
                        PendingIntent.getBroadcast(this, 1, reply, PendingIntent.FLAG_MUTABLE))
                        .addRemoteInput(choices).addRemoteInput(text).build())
                // No button: it has no title.
                .addAction(action("", broadcast(this, "untitled")).build())
                .addAction(action("Open", open(this)).build())
                .addAction(action("Save", PendingIntent.getService(this, 3,
                        new Intent("save").setClass(this, ActionService.class),
                        PendingIntent.FLAG_IMMUTABLE)).build())
                .addAction(action("Fourth", broadcast(this, "fourth")).build())
                .addAction(new Notification.Action.Builder(
                        Icon.createWithResource(this, R.drawable.glyph), "Map",
                        broadcast(this, "map")).setContextual(true)
                        .setAuthenticationRequired(true).build())
                .build());
        nm.notify("once", ID, builder(this, "Once")
                .addAction(action("Pay", PendingIntent.getBroadcast(this, 6,
                        new Intent("once").setClass(this, ActionReceiver.class),
                        PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT)).build())
                .build());
        MainActivity.step("posted");
        finish();
    }

    static Notification.Builder builder(Context c, String title) {
        return new Notification.Builder(c, "actions").setSmallIcon(R.drawable.glyph)
                .setContentTitle(title);
    }

    static Notification.Action.Builder action(String title, PendingIntent intent) {
        return new Notification.Action.Builder((Icon) null, title, intent);
    }

    static PendingIntent broadcast(Context c, String name) {
        return PendingIntent.getBroadcast(c, 2, new Intent(name).setClass(c, ActionReceiver.class),
                PendingIntent.FLAG_IMMUTABLE);
    }

    static PendingIntent open(Context c) {
        return PendingIntent.getActivity(c, 4,
                new Intent(c, ThreadActivity.class).putExtra("by", "open"),
                PendingIntent.FLAG_IMMUTABLE);
    }
}
