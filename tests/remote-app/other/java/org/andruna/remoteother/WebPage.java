package org.andruna.remoteother;

import android.app.Activity;
import android.os.Bundle;
import android.view.KeyEvent;

/** A page with a web view in {@code :web}; E asks it something. */
public class WebPage extends Activity {
    private Web mWeb;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mWeb = new Web(this);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        OtherService.report("page focus " + focus);
    }

    /** Before the web view gets the key, which has the focus. */
    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        if (e.getKeyCode() == KeyEvent.KEYCODE_E) {
            if (e.getAction() == KeyEvent.ACTION_DOWN) {
                mWeb.ask();
            }
            return true;
        }
        return super.dispatchKeyEvent(e);
    }
}
