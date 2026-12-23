package org.andruna.remoteother;

import android.app.Application;
import android.app.Service;
import android.content.Intent;
import android.os.IBinder;
import android.os.Process;
import android.util.Log;

/** Reports its process. */
public class OtherService extends Service {
    static void report(String what) {
        Log.w("RemoteOther", "remote: other " + what + " " + Application.getProcessName() + " "
                + Process.myPid() + " uid " + Process.myUid());
    }

    @Override
    public int onStartCommand(Intent i, int flags, int startId) {
        report("service in");
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
