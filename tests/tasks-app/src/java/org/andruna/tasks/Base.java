package org.andruna.tasks;

import android.app.Activity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.KeyEvent;
import android.widget.TextView;

/**
 * An activity that reports its callbacks ("tasks: home#1 resume") and takes
 * the test's commands as key presses. It does nothing about Back: that is
 * Android's default.
 */
abstract class Base extends Activity {
    static final String TAG = "AndrunaTasks";
    private static int sCreated;
    /** The home screen that stopped last. */
    private static Base sStopped;

    private String mName;

    static void say(String what) {
        Log.w(TAG, "tasks: " + what);
    }

    void report(String what) {
        say(mName + " " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String name = getClass().getSimpleName().replace("Activity", "").toLowerCase();
        mName = name + "#" + (++sCreated);
        TextView v = new TextView(this);
        v.setText(mName);
        v.setTextSize(32);
        v.setBackgroundColor(Color.WHITE);
        v.setFocusable(true);
        v.setFocusableInTouchMode(true);
        setContentView(v);
        v.requestFocus();
        report("create");
        report("pauses " + prefs().getInt("pauses", 0));
        if (state != null) {
            report("restored " + state.getString("name"));
        }
    }

    private SharedPreferences prefs() {
        return getSharedPreferences("tasks", MODE_PRIVATE);
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        report("restart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Configuration c = getResources().getConfiguration();
        report("config " + c.getLocales().get(0).getLanguage() + " " + c.screenWidthDp + "x"
                + c.screenHeightDp);
        report("resume");
    }

    @Override
    protected void onPause() {
        report("pause");
        // Written by the time onStop returned, as Android promises.
        prefs().edit().putInt("pauses", prefs().getInt("pauses", 0) + 1).apply();
        super.onPause();
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putString("name", mName);
    }

    @Override
    protected void onStop() {
        report("stop");
        sStopped = this;
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        report("destroy finishing=" + isFinishing());
        super.onDestroy();
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        report("focus " + focused);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        report("result " + request + " " + result + " "
                + (data != null ? data.getStringExtra("from") : "-"));
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        switch (code) {
            case KeyEvent.KEYCODE_D:
                startActivityForResult(new Intent(this, DetailActivity.class), 5);
                return true;
            case KeyEvent.KEYCODE_L:
                startActivity(new Intent(this, LoginActivity.class));
                return true;
            case KeyEvent.KEYCODE_F:
                finish();
                return true;
            case KeyEvent.KEYCODE_A:
                // Android refuses it to an activity with a result set.
                setResult(RESULT_CANCELED, null);
                finishAffinity();
                return true;
            case KeyEvent.KEYCODE_T:
                finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_B:
                report("moved " + moveTaskToBack(false));
                return true;
            case KeyEvent.KEYCODE_M:
                report("moved " + moveTaskToBack(true));
                return true;
            case KeyEvent.KEYCODE_N:
                // Finishes first: the next activity must not go back to it.
                finish();
                startActivity(new Intent(this, HomeActivity.class));
                return true;
            case KeyEvent.KEYCODE_S:
                startService(new Intent(this, TickService.class));
                return true;
            case KeyEvent.KEYCODE_O:
                startActivity(new Intent(this, OverlayActivity.class));
                return true;
            case KeyEvent.KEYCODE_C:
                startActivity(new Intent(this, SlowActivity.class));
                return true;
            case KeyEvent.KEYCODE_G:
                report("released " + sStopped.releaseInstance());
                return true;
            case KeyEvent.KEYCODE_W:
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("https://example.com/")));
                return true;
            case KeyEvent.KEYCODE_H:
                report("hangs");
                SystemClock.sleep(60_000);
                return true;
            case KeyEvent.KEYCODE_R:
                report("root " + isTaskRoot() + " task " + (getTaskId() > 0));
                return true;
            default:
                return super.onKeyDown(code, event);
        }
    }
}
