package org.andruna.tasks;

import android.os.Bundle;
import android.view.WindowManager;

/** A small screen that lets touches beside it through to the one below. */
public final class FloatActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
        getWindow().setLayout(400, 300);
    }
}
