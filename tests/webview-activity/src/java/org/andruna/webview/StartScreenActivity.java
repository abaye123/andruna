package org.andruna.webview;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.view.View;

/**
 * A start screen: opens {@link OpenerActivity} once it is shown and
 * finishes when that one is, as many apps start.
 */
public class StartScreenActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(Color.RED);
        setContentView(v);
        v.postDelayed(() -> {
            startActivity(new Intent(this, OpenerActivity.class));
            v.postDelayed(this::finish, 1_000);
        }, 500);
    }
}
