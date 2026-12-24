package org.andruna.gms;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.IBinder;
import android.util.Log;

/**
 * Uses the services of microG that run in processes of their own (ADR 0262):
 * registers for push messages, as the old client library does
 * ({@code :persistent}), and binds the attestation service
 * ({@code com.google.android.gms.unstable}).
 */
public class ProcessesActivity extends Activity implements ServiceConnection {
    private static final String GMS = "com.google.android.gms";

    private static void report(String s) {
        Log.w("GmsTest", "gms: processes " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        PendingIntent me = PendingIntent.getBroadcast(this, 0,
                new Intent().setPackage(getPackageName()), PendingIntent.FLAG_IMMUTABLE);
        report("push " + startService(new Intent("com.google.android.c2dm.intent.REGISTER")
                .setPackage(GMS).putExtra("app", me).putExtra("sender", "1")));
        report("bind " + bindService(
                new Intent("com.google.android.gms.droidguard.service.START").setPackage(GMS),
                this, Context.BIND_AUTO_CREATE));
    }

    @Override
    public void onServiceConnected(ComponentName n, IBinder b) {
        report("connected " + n.getShortClassName());
    }

    @Override
    public void onServiceDisconnected(ComponentName n) {
        report("disconnected " + n.getShortClassName());
    }
}
