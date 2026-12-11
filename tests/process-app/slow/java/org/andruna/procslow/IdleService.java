package org.andruna.procslow;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;

/** A service with nothing to do. */
public class IdleService extends Service {
    @Override
    public IBinder onBind(Intent intent) {
        return new Binder();
    }
}
