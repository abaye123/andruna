package org.andruna.exits;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** A component that is not exported; the app enables and disables it. */
public class HiddenReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
    }
}
