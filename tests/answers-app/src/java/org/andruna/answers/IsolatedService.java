package org.andruna.answers;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

/** An isolated service with a class, beside the one that is in a library. */
public class IsolatedService extends Service {
    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
