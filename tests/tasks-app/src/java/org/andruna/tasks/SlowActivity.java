package org.andruna.tasks;

import android.os.Bundle;
import android.os.SystemClock;

/** A screen that takes long to create, so that its window changes meanwhile. */
public final class SlowActivity extends Base {
    private static boolean sSlept;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (!sSlept) {
            sSlept = true;
            SystemClock.sleep(2000);
        }
    }
}
