package org.andruna.remoteother;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.view.KeyEvent;
import android.widget.TextView;

/** S starts the service in the slow process, G the one with the common name. */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Other");
        setContentView(t);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        OtherService.report("focus " + focus);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        switch (code) {
            case KeyEvent.KEYCODE_S:
                startService(new Intent(this, OtherService.class));
                return true;
            case KeyEvent.KEYCODE_G:
                startService(new Intent(this, CommonService.class));
                return true;
            default:
                return super.onKeyDown(code, e);
        }
    }
}
