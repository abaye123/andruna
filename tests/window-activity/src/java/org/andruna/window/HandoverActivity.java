package org.andruna.window;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.view.View;

/**
 * window_handover.apk: the first of three activities that follow each other
 * in one task window. Its window is drawn on the CPU (hardwareAccelerated
 * off); {@link Next}'s are drawn by HWUI. Each opens the next a while after
 * its window has focus and finishes, so the last one's window gets the
 * compositor surface the first one's drew into, as an app's start activity,
 * its welcome screen and the screen after that do.
 */
public class HandoverActivity extends Activity {
    static final int[] COLORS = {0xFFC62828, 0xFF1565C0, 0xFF2E7D32};
    private static final String STEP = "step";
    private boolean opened;

    /** The activities after the first, drawn by HWUI. */
    public static final class Next extends HandoverActivity {
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(COLORS[getIntent().getIntExtra(STEP, 0)]);
        setContentView(v);
    }

    @Override
    protected void onResume() {
        super.onResume();
        int next = getIntent().getIntExtra(STEP, 0) + 1;
        if (opened || next == COLORS.length) return;
        opened = true;
        getWindow().getDecorView().postDelayed(() -> {
            startActivity(new Intent(this, Next.class).putExtra(STEP, next));
            finish();
        }, 1500);
    }
}
