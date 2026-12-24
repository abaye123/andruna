package org.andruna.remote;

import android.os.SystemClock;

/**
 * An activity in the main process that another process's opens. It takes its
 * time to finish: the one below is resumed while this one still has its
 * window.
 */
public class TopActivity extends PageActivity {
    @Override
    protected void onPause() {
        super.onPause();
        if (isFinishing()) {
            SystemClock.sleep(1000);
        }
    }
}
