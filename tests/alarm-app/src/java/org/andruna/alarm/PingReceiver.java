package org.andruna.alarm;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * The manifest receiver: an explicit broadcast reaches it in the running
 * process, and an alarm that was kept while Andruna was stopped in a new one
 * (crates/andruna-sysd/tests/idle_stop.rs).
 */
public class PingReceiver extends BroadcastReceiver {
    static final String KEPT = "org.andruna.alarm.KEPT";

    @Override
    public void onReceive(Context c, Intent i) {
        if (KEPT.equals(i.getAction())) {
            MainActivity.report("kept alarm " + i.getStringExtra("text"));
            return;
        }
        MainActivity.report("manifest receiver");
    }
}
