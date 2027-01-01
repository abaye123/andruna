package org.andruna.window;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.os.Bundle;
import android.util.Log;
import android.view.KeyEvent;
import android.view.View;

/**
 * window_orientation.apk: an activity that asks for an orientation on a
 * key (L landscape, P portrait, U none), opens {@link WideActivity} (W) or
 * {@link KeepActivity} (K) and finishes (F). Its background fills its window, and it reports the
 * configuration it was created with and every later one, for
 * crates/andruna-sysd/tests/window_activity.rs.
 */
public class OrientationActivity extends Activity {
    private void report(String what, Configuration c) {
        // A warning, so it reaches sysd's log at the default priority.
        Log.w("WindowActivity", "orientation: " + getClass().getSimpleName() + " " + what + " "
                + (c.orientation == Configuration.ORIENTATION_LANDSCAPE ? "landscape" : "portrait")
                + " " + c.screenWidthDp + "x" + c.screenHeightDp);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(MainActivity.BACKGROUND);
        setContentView(v);
        report("create", getResources().getConfiguration());
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("resume", getResources().getConfiguration());
    }

    @Override
    public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        report("changed", config);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        switch (code) {
            case KeyEvent.KEYCODE_L:
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
                return true;
            case KeyEvent.KEYCODE_P:
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_PORTRAIT);
                return true;
            case KeyEvent.KEYCODE_U:
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
                return true;
            case KeyEvent.KEYCODE_W:
                startActivity(new Intent(this, WideActivity.class));
                return true;
            case KeyEvent.KEYCODE_K:
                startActivity(new Intent(this, KeepActivity.class));
                return true;
            case KeyEvent.KEYCODE_F:
                finish();
                return true;
            default:
                return super.onKeyDown(code, event);
        }
    }
}
