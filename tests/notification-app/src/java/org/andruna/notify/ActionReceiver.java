package org.andruna.notify;

import android.app.NotificationManager;
import android.app.RemoteInput;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;

/** Gets the broadcasts of the notification's actions and reports them. */
public class ActionReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String name = intent.getAction();
        Bundle typed = RemoteInput.getResultsFromIntent(intent);
        MainActivity.step("action " + name
                + (typed == null ? "" : " [" + typed.getCharSequence("text") + "] source "
                        + RemoteInput.getResultsSource(intent))
                + ((intent.getFlags() & Intent.FLAG_RECEIVER_FOREGROUND) != 0
                        ? " foreground" : ""));
        if ("reply".equals(name)) {
            // As messengers do: the notification shows that it was sent.
            context.getSystemService(NotificationManager.class).notify("chat", ActionsActivity.ID,
                    ActionsActivity.builder(context, "Sent")
                            .addAction(ActionsActivity.action("Undo",
                                    ActionsActivity.broadcast(context, "undo")).build())
                            .addAction(ActionsActivity.action("Jump",
                                    ActionsActivity.broadcast(context, "jump")).build())
                            .addAction(ActionsActivity.action("Open",
                                    ActionsActivity.open(context)).build())
                            .build());
        } else if ("jump".equals(name)) {
            // A notification trampoline, which Android 12 and later blocks.
            context.startActivity(new Intent(context, ThreadActivity.class)
                    .putExtra("by", "jump").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            MainActivity.step("jumped");
        }
    }
}
