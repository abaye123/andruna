package org.andruna.bgsender;

import android.app.Activity;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.IBinder;
import android.os.SystemClock;
import android.util.Log;

/**
 * Background work in another app's process (ADR 0104 amendment), for
 * crates/andruna-sysd/tests/background.rs. The target app
 * (org.andruna.bgtarget) does not run; this app:
 *
 * <ul>
 *   <li>sends an ordered broadcast to the target's exported manifest
 *       receiver, which starts the target's process without a window, and
 *       reports the result the receiver set;</li>
 *   <li>starts and binds the target's exported service, then unbinds and
 *       stops it;</li>
 *   <li>binds the target's service that is not exported, which is
 *       refused with a SecurityException;</li>
 *   <li>schedules a persisted job of its own due in 20 s ({@link PingJob}),
 *       which runs after the test has stopped this process.</li>
 * </ul>
 *
 * Each event is logged as a warning ("bg-sender: ..."), which sysd's log
 * keeps.
 */
public class MainActivity extends Activity {
    static final String TARGET = "org.andruna.bgtarget";
    static final long JOB_LATENCY_MS = 20_000;

    static void report(String what) {
        Log.w("BgSender", "bg-sender: " + what + " at " + SystemClock.elapsedRealtime() + " ms");
    }

    private Context mApp;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mApp = getApplicationContext();
        Intent ping = new Intent("org.andruna.bgtarget.PING")
                .setComponent(new ComponentName(TARGET, TARGET + ".PingReceiver"));
        mApp.sendOrderedBroadcast(ping, null, new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                report("broadcast result " + getResultCode() + " " + getResultData());
                services();
            }
        }, null, 0, null, null);
        report("broadcast sent");
        // A persisted job due in 20 s: the test stops this process first, so
        // the job scheduler has sysd start it again without a window.
        JobScheduler js = getSystemService(JobScheduler.class);
        int r = js.schedule(new JobInfo.Builder(7, new ComponentName(this, PingJob.class))
                .setMinimumLatency(JOB_LATENCY_MS)
                .setOverrideDeadline(JOB_LATENCY_MS + 30_000)
                .setPersisted(true)
                .build());
        report("job scheduled " + (r == JobScheduler.RESULT_SUCCESS));
        // Theme.NoDisplay: the activity ends before onResume; the work goes
        // on in the application context.
        finish();
    }

    private void services() {
        Intent echo = new Intent().setComponent(new ComponentName(TARGET, TARGET + ".EchoService"));
        ComponentName started = mApp.startService(echo);
        report("startService " + (started != null ? started.getClassName() : "null"));
        ServiceConnection conn = new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder service) {
                report("connected " + name.getClassName() + " " + (service != null));
                mApp.unbindService(this);
                report("stopService " + mApp.stopService(echo));
                byAction();
                refused();
            }

            @Override
            public void onServiceDisconnected(ComponentName name) {
                report("disconnected");
            }
        };
        report("bindService " + mApp.bindService(echo, conn, Context.BIND_AUTO_CREATE));
    }

    /** A package and an action name a service; no match is no error. */
    private void byAction() {
        Intent echo = new Intent("org.andruna.bgtarget.ECHO").setPackage(TARGET);
        ComponentName started = mApp.startService(echo);
        report("by action " + (started != null ? started.getClassName() : "null"));
        report("by action stopped " + mApp.stopService(echo));
        Intent none = new Intent("org.andruna.bgtarget.NONE").setPackage(TARGET);
        report("no match " + mApp.startService(none) + " " + mApp.stopService(none));
    }

    private void refused() {
        Intent priv = new Intent()
                .setComponent(new ComponentName(TARGET, TARGET + ".PrivateService"));
        try {
            boolean bound = mApp.bindService(priv, new ServiceConnection() {
                @Override
                public void onServiceConnected(ComponentName name, IBinder service) {
                    report("private connected");
                }

                @Override
                public void onServiceDisconnected(ComponentName name) {
                }
            }, Context.BIND_AUTO_CREATE);
            report("private bindService " + bound);
        } catch (SecurityException e) {
            report("private refused");
        }
        report("done");
    }
}
