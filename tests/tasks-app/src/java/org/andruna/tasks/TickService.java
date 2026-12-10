package org.andruna.tasks;

import android.app.Service;
import android.content.Intent;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/** A started service that counts until it stops itself after 20 ticks. */
public final class TickService extends Service {
    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private int mTicks;

    @Override
    public void onCreate() {
        super.onCreate();
        tick();
    }

    private void tick() {
        Base.say("tick " + (++mTicks));
        if (mTicks == 20) {
            stopSelf();
            return;
        }
        mHandler.postDelayed(this::tick, 250);
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
