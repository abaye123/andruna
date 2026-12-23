package org.andruna.remote;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Process;

/** Finishes an ordered broadcast from another thread, with its pid as the result. */
public class RemoteReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context c, Intent i) {
        App.report("event " + i.getAction());
        PendingResult result = goAsync();
        new Thread(() -> {
            if (isOrderedBroadcast()) {
                result.setResultCode(Process.myPid());
            }
            result.finish();
        }).start();
    }
}
