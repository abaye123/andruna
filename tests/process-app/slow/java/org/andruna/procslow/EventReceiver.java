package org.andruna.procslow;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/** Reports each broadcast it gets. */
public class EventReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        Log.w("ProcSlow", "proc: slow event " + i.getStringExtra("name"));
    }
}
