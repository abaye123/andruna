package org.andruna.exitwatch;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Bundle;
import android.util.Log;

import java.util.Arrays;

/**
 * Reports the exit test app's ACTION_PACKAGE_CHANGED as "watch: ...", and
 * has that app's process started without a window for its WakeReceiver.
 */
public class MainActivity extends Activity {
    private static final String EXITS = "org.andruna.exits";

    private static void report(String line) {
        Log.w("ExitTest", "watch: " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        IntentFilter f = new IntentFilter(Intent.ACTION_PACKAGE_CHANGED);
        f.addDataScheme("package");
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                report("changed " + i.getData().getSchemeSpecificPart() + " "
                        + Arrays.toString(i.getStringArrayExtra(
                                Intent.EXTRA_CHANGED_COMPONENT_NAME_LIST)) + " dont_kill="
                        + i.getBooleanExtra(Intent.EXTRA_DONT_KILL_APP, false));
            }
        }, f);
        report("ready");
        sendBroadcast(new Intent().setClassName(EXITS, EXITS + ".WakeReceiver"));
    }
}
