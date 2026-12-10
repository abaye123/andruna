package org.andruna.exits;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Process;
import android.util.Log;

import java.io.IOException;
import java.util.Arrays;
import java.util.List;

/**
 * The exit records test app (crates/andruna-sysd/tests/exit_records.rs). On
 * each start it reports its exit records, newest first, and then ends in the
 * way their number says, or waits to be ended. Reports are at warning level
 * (which sysd keeps), as "exits: ...".
 */
public class MainActivity extends Activity {
    private static void report(String line) {
        Log.w("ExitTest", "exits: " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        List<ApplicationExitInfo> l = getSystemService(ActivityManager.class)
                .getHistoricalProcessExitReasons(null, 0, 0);
        for (int i = 0; i < l.size(); i++) {
            ApplicationExitInfo e = l.get(i);
            report("record " + i + " reason=" + e.getReason() + " status=" + e.getStatus()
                    + " pid=" + e.getPid() + " importance=" + e.getImportance()
                    + " process=" + e.getProcessName() + " own_uid="
                    + (e.getPackageUid() == Process.myUid()) + " text=" + e.getDescription());
        }
        report("run " + l.size());
        // After onResume: the app is in the foreground when it ends.
        new Handler().postDelayed(() -> run(l.size()), 1_000);
    }

    private void run(int step) {
        PackageManager pm = getPackageManager();
        ComponentName open = new ComponentName(this, OpenReceiver.class);
        ComponentName hidden = new ComponentName(this, HiddenReceiver.class);
        switch (step) {
            case 0:
                System.exit(3);
                break;
            case 1:
                // A handler of its own that logs a lot after the framework's
                // report, as crash reporters in apps do.
                Thread.UncaughtExceptionHandler last =
                        Thread.getDefaultUncaughtExceptionHandler();
                Thread.setDefaultUncaughtExceptionHandler((t, e) -> {
                    for (int i = 0; i < 300; i++) {
                        Log.e("ExitTest", "after the crash " + i);
                    }
                    last.uncaughtException(t, e);
                });
                throw new IllegalStateException("thrown by the test",
                        new IOException("the cause in the test"));
            case 2:
                // ART's handler puts the default action back and returns: a
                // fault comes again by itself, a sent signal does not.
                Process.sendSignal(Process.myPid(), 11);
                Process.sendSignal(Process.myPid(), 11);
                break;
            case 3:
                // Once the user has seen the app for a while.
                new Handler().postDelayed(
                        () -> Process.killProcess(Process.myPid()), 5_000);
                break;
            case 10:
                // First without ending the app, which hears of it itself.
                IntentFilter f = new IntentFilter(Intent.ACTION_PACKAGE_CHANGED);
                f.addDataScheme("package");
                registerReceiver(new BroadcastReceiver() {
                    private int mSeen;

                    @Override
                    public void onReceive(Context c, Intent i) {
                        report("changed " + Arrays.toString(i.getStringArrayExtra(
                                Intent.EXTRA_CHANGED_COMPONENT_NAME_LIST)) + " dont_kill="
                                + i.getBooleanExtra(Intent.EXTRA_DONT_KILL_APP, false));
                        if (++mSeen == 2) {
                            pm.setComponentEnabledSetting(open,
                                    PackageManager.COMPONENT_ENABLED_STATE_DEFAULT, 0);
                        }
                    }
                }, f);
                pm.setComponentEnabledSetting(open,
                        PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                        PackageManager.DONT_KILL_APP);
                pm.setComponentEnabledSetting(hidden,
                        PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                        PackageManager.DONT_KILL_APP);
                report("states " + pm.getComponentEnabledSetting(open) + " "
                        + pm.getComponentEnabledSetting(hidden));
                break;
            case 11:
                pm.setComponentEnabledSettings(List.of(
                        new PackageManager.ComponentEnabledSetting(open,
                                PackageManager.COMPONENT_ENABLED_STATE_ENABLED, 0),
                        new PackageManager.ComponentEnabledSetting(hidden,
                                PackageManager.COMPONENT_ENABLED_STATE_ENABLED, 0)));
                break;
            case 12:
                report("package state " + pm.getApplicationEnabledSetting(getPackageName())
                        + " " + getApplicationInfo().enabled);
                pm.setApplicationEnabledSetting(getPackageName(),
                        PackageManager.COMPONENT_ENABLED_STATE_DISABLED, 0);
                break;
            default:
                report("waiting");
        }
    }
}
