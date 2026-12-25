package org.andruna.sizes;

import android.app.ActivityManager;
import android.app.Service;
import android.content.Intent;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/** Starts the main process's service once that process is gone. */
public class SideService extends Service {
    private final Handler mHandler = new Handler(Looper.getMainLooper());

    @Override
    public int onStartCommand(Intent i, int flags, int id) {
        App.foreground(this);
        App.report("side runs");
        mHandler.postDelayed(this::look, 200);
        return START_NOT_STICKY;
    }

    private void look() {
        for (ActivityManager.RunningAppProcessInfo p :
                getSystemService(ActivityManager.class).getRunningAppProcesses()) {
            if (p.processName.equals(getPackageName())) {
                mHandler.postDelayed(this::look, 200);
                return;
            }
        }
        App.report("side starts the main process");
        startForegroundService(new Intent(this, MainService.class));
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
