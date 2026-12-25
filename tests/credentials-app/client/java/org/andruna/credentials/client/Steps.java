package org.andruna.credentials.client;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;

/** Runs steps on a thread once it is resumed. */
abstract class Steps extends Activity {
    private boolean mStarted;
    volatile boolean mResumed;

    abstract void run() throws Exception;

    void say(String text) {
        Log.w(Ask.TAG, getPackageName() + " " + text);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(new android.view.View(this));
    }

    @Override
    protected void onResume() {
        super.onResume();
        mResumed = true;
        if (!mStarted) {
            mStarted = true;
            new Thread(() -> {
                try {
                    run();
                } catch (Throwable t) {
                    say("FAILED " + t);
                }
                say("done");
            }).start();
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        mResumed = false;
    }

    void waitUntil(boolean resumed) throws Exception {
        for (int i = 0; i < 600 && mResumed != resumed; i++) {
            Thread.sleep(50);
        }
        if (mResumed != resumed) {
            say("FAILED not " + (resumed ? "resumed" : "paused"));
        }
    }
}
