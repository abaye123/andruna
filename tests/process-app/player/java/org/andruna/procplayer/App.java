package org.andruna.procplayer;

import android.app.ActivityManager;
import android.app.Application;
import android.os.Process;
import android.util.Log;

/** Reports its process and each memory level it is told. */
public class App extends Application {
    static void report(String what) {
        Log.w("ProcPlayer", "proc: player " + what);
    }

    /** How important the app's process is now. */
    static int importance() {
        ActivityManager.RunningAppProcessInfo me = new ActivityManager.RunningAppProcessInfo();
        ActivityManager.getMyMemoryState(me);
        return me.importance;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        report("process " + Process.myPid());
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        report("trim " + level);
    }
}
