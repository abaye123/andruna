package org.andruna.documents;

import android.os.Bundle;
import android.os.SystemClock;

/** A page of whatever started it, in its task. */
public class PageActivity extends Base {
    /** How long it takes to be created. */
    static final String SLOW_MS = "slow_ms";

    @Override
    protected void onCreate(Bundle state) {
        SystemClock.sleep(getIntent().getIntExtra(SLOW_MS, 0));
        super.onCreate(state);
    }

    /**
     * A key that comes before the first layout attached the window finds no
     * back callback: Android gives no window the focus that early.
     */
    @Override
    public void onWindowFocusChanged(boolean focus) {
        if (focus && !getWindow().getDecorView().isAttachedToWindow()) {
            report("has the focus too early");
        }
        super.onWindowFocusChanged(focus);
    }

    @Override
    String name() {
        return "page";
    }

    @Override
    boolean pressed(int code) {
        return false;
    }
}
