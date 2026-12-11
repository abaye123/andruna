package org.andruna.procplayer;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Reports the service's count and the process's importance, or tries to
 * start the service as one in the background.
 */
public class EventReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        if (!"start".equals(i.getStringExtra("name"))) {
            App.report("count " + PlayerService.sCount + " importance " + App.importance());
            return;
        }
        try {
            c.startService(new Intent(c, PlayerService.class));
            App.report("start allowed");
        } catch (IllegalStateException e) {
            App.report("start refused " + e.getClass().getSimpleName());
        }
    }
}
