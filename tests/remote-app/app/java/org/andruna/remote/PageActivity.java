package org.andruna.remote;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.os.Process;
import android.view.KeyEvent;
import android.webkit.WebView;
import android.widget.TextView;

/**
 * An activity in a process of its own, {@code :page}. Its reports start with
 * its class, which tells it from the ones that extend it.
 */
public class PageActivity extends Activity {
    private void report(String what) {
        App.report(getClass().getSimpleName() + " " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText(getClass().getSimpleName());
        setContentView(t);
        report("created in " + Process.myPid() + " task " + getTaskId() + " root "
                + isTaskRoot() + " by " + getCallingActivity());
    }

    @Override
    protected void onNewIntent(Intent i) {
        report("again " + i.getAction());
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
    protected void onDestroy() {
        super.onDestroy();
        report("destroyed");
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        report("focus " + focus);
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        switch (code) {
            case KeyEvent.KEYCODE_Y:
                setResult(5, new Intent().putExtra("pid", Process.myPid()));
                finish();
                return true;
            case KeyEvent.KEYCODE_T:
                // On top of this one, in the main process.
                startActivity(new Intent(this, TopActivity.class));
                return true;
            case KeyEvent.KEYCODE_M:
                report("back " + moveTaskToBack(true));
                return true;
            case KeyEvent.KEYCODE_X:
                throw new IllegalStateException("the page crashes");
            case KeyEvent.KEYCODE_W:
                try {
                    WebView.setDataDirectorySuffix("page");
                    WebView w = new WebView(this);
                    setContentView(w);
                    report("web made");
                } catch (RuntimeException x) {
                    report("web " + x.getMessage());
                }
                return true;
            default:
                return super.onKeyDown(code, e);
        }
    }
}
