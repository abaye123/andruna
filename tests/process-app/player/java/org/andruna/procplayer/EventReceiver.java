package org.andruna.procplayer;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Reports the service's count and the process's importance, or tries to
 * start a service as an app in the background.
 */
public class EventReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        if (!"start".equals(i.getStringExtra("name"))) {
            App.report("count " + PlayerService.sCount + " importance " + App.importance());
            return;
        }
        App.report(App.startHelper(c));
    }
}
