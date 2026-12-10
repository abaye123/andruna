package org.andruna.connectivity;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Must not be called: Android sends this only to apps of API 23 or lower. */
public class ManifestReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        MainActivity.report("sent", "manifest receiver called");
    }
}
