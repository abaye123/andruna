package org.andruna.dragother;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

/** Says every drag event it gets; an app for Android 6 gets none. */
public final class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(Color.CYAN);
        v.setOnDragListener((view, e) -> {
            Log.w("DragOther", "drag-in: other heard " + e.getAction());
            return true;
        });
        setContentView(v);
    }
}
