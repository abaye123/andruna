package org.andruna.webview;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.view.View;

/**
 * A plain screen that opens {@link ClickActivity} above it after two
 * seconds, so the WebView's window has a surface of its own above this
 * one's (ADR 0108).
 */
public class OpenerActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(Color.BLUE);
        setContentView(v);
        v.postDelayed(() -> startActivity(new Intent(this, ClickActivity.class)), 2_000);
    }
}
