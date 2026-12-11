package org.andruna.procservice;

import android.app.Activity;
import android.os.Bundle;
import android.os.Process;
import android.view.KeyEvent;
import android.widget.TextView;

/** A second screen, started by its name; F5 finishes it. */
public class OtherActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Other");
        setContentView(t);
        CounterService.report("other in " + Process.myPid());
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        if (e.getKeyCode() == KeyEvent.KEYCODE_F5) {
            if (e.getAction() == KeyEvent.ACTION_DOWN) {
                finish();
            }
            return true;
        }
        return super.dispatchKeyEvent(e);
    }
}
