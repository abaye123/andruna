package org.andruna.window;

import android.os.Bundle;
import android.view.KeyEvent;

/**
 * An activity locked to portrait that cannot be created a second time, as
 * the one of report 234: it throws, unless R allowed it once.
 */
public final class KeepActivity extends OrientationActivity {
    private static boolean sAgain;

    @Override
    protected void onCreate(Bundle state) {
        if (state != null && !sAgain) {
            throw new IndexOutOfBoundsException("created again");
        }
        sAgain = false;
        super.onCreate(state);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        if (code == KeyEvent.KEYCODE_R) {
            sAgain = true;
            return true;
        }
        return super.onKeyDown(code, event);
    }
}
