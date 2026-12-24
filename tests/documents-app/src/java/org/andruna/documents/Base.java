package org.andruna.documents;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.KeyEvent;
import android.widget.TextView;

/** Reports its callbacks; every report starts with the activity's name. */
abstract class Base extends Activity {
    TextView mText;

    /** The name the reports start with. */
    abstract String name();

    void report(String what) {
        Log.w("Documents", "documents: " + name() + " " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mText = new TextView(this);
        mText.setText(name());
        setContentView(mText);
        report("created task " + getTaskId() + " root " + isTaskRoot());
    }

    @Override
    protected void onNewIntent(Intent i) {
        report("again");
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("resumed");
    }

    @Override
    protected void onPause() {
        super.onPause();
        report("paused");
    }

    @Override
    protected void onStop() {
        super.onStop();
        report("stopped");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        report("destroyed");
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        report("focus " + focus);
    }

    /** What the key does; false: only its report. */
    abstract boolean pressed(int code);

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        if (code == KeyEvent.KEYCODE_BACK) {
            return super.onKeyDown(code, e);
        }
        report("key " + KeyEvent.keyCodeToString(code));
        return pressed(code) || super.onKeyDown(code, e);
    }
}
