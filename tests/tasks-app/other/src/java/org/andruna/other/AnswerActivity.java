package org.andruna.other;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.util.Log;
import android.view.KeyEvent;
import android.widget.TextView;

/**
 * A screen another app opens for a result: it reports as the activities of
 * org.andruna.tasks do, and answers when F is pressed.
 */
public class AnswerActivity extends Activity {
    private static int sCreated;

    private String mName;

    void report(String what) {
        Log.w("AndrunaTasks", "tasks: " + mName + " " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mName = getClass().getSimpleName().replace("Activity", "").toLowerCase() + "#"
                + (++sCreated);
        TextView v = new TextView(this);
        v.setText(mName);
        v.setTextSize(32);
        v.setBackgroundColor(Color.YELLOW);
        v.setFocusable(true);
        v.setFocusableInTouchMode(true);
        setContentView(v);
        v.requestFocus();
        report("create");
        report("asked " + getIntent().getStringExtra("word") + " by " + getCallingPackage());
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("resume");
    }

    @Override
    protected void onDestroy() {
        report("destroy finishing=" + isFinishing());
        super.onDestroy();
    }

    Intent answer() {
        return new Intent().putExtra("from", "other");
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        if (code == KeyEvent.KEYCODE_F) {
            setResult(9, answer());
            finish();
            return true;
        }
        return super.onKeyDown(code, event);
    }
}
