package org.andruna.procplayer;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.os.Process;
import android.view.KeyEvent;
import android.widget.TextView;

/**
 * P plays in a foreground service, X stops it, I reports the importance, T
 * starts a service that stops with the task.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Player");
        setContentView(t);
        App.report("activity in " + Process.myPid() + " sees " + PlayerService.sCount);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        App.report("focus " + focus);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        Intent service = new Intent(this, PlayerService.class);
        switch (code) {
            case KeyEvent.KEYCODE_P:
                startForegroundService(service);
                return true;
            case KeyEvent.KEYCODE_X:
                App.report("stop " + stopService(service));
                return true;
            case KeyEvent.KEYCODE_T:
                startService(new Intent(this, WithTaskService.class));
                return true;
            case KeyEvent.KEYCODE_I:
                App.report("importance " + App.importance());
                return true;
            default:
                return super.onKeyDown(code, e);
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        App.report("activity destroyed");
    }
}
