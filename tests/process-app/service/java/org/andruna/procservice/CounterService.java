package org.andruna.procservice;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.Process;
import android.util.Log;

/**
 * A sticky service that counts five times a second, as a player plays: its
 * count and its process tell whether it went on or began again. The first
 * transaction of its binder answers both.
 */
public class CounterService extends Service {
    static int sCount;

    static void report(String what) {
        Log.w("ProcService", "proc: service " + what);
    }

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private final Runnable mTick = new Runnable() {
        @Override
        public void run() {
            sCount++;
            mHandler.postDelayed(this, 200);
        }
    };

    @Override
    public void onCreate() {
        sCount = 0;
        mHandler.post(mTick);
        report("created in " + Process.myPid());
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        report("start " + (intent != null ? intent.getAction() : "none"));
        return START_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
                reply.writeInt(Process.myPid());
                reply.writeInt(sCount);
                return true;
            }
        };
    }

    @Override
    public void onDestroy() {
        mHandler.removeCallbacks(mTick);
        report("destroyed");
    }
}
