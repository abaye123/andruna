package org.andruna.procservice;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Reports each broadcast it gets. */
public class EventReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        CounterService.report("event " + i.getStringExtra("name"));
    }
}
