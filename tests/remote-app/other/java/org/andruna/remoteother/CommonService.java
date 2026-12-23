package org.andruna.remoteother;

import android.content.Intent;

/** In a process called as one of the first package. */
public class CommonService extends OtherService {
    @Override
    public int onStartCommand(Intent i, int flags, int startId) {
        report("common in");
        return START_NOT_STICKY;
    }
}
