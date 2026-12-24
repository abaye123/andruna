package org.andruna.remote;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;
import android.os.Process;

/**
 * Restarts the app from a process of its own: ends the main process, starts
 * its activity in a cleared task and ends itself.
 */
public class RestartPage extends Activity {
    /** The app's first activity, in place of all there is. */
    static Intent fresh(Context c) {
        return new Intent(c, MainActivity.class).addFlags(
                Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        App.report("restarts " + getIntent().getIntExtra("main", 0));
        Process.killProcess(getIntent().getIntExtra("main", 0));
        startActivity(fresh(this));
        finish();
        Runtime.getRuntime().exit(0);
    }
}
