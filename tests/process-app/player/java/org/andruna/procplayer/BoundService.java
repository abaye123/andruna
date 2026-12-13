package org.andruna.procplayer;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;

/**
 * A service other apps bind to. When the last client lets go it starts
 * another service of its app from onDestroy, as a location service stops
 * the provider it used, and says whether that start was allowed.
 */
public class BoundService extends Service {
    @Override
    public void onCreate() {
        App.report("bound created");
    }

    @Override
    public IBinder onBind(Intent intent) {
        return new Binder();
    }

    @Override
    public void onDestroy() {
        App.report("bound destroyed " + App.startHelper(this));
    }
}
