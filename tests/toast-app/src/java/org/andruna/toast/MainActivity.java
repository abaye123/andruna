package org.andruna.toast;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.widget.Toast;

/**
 * Shows a toast with a view of its own, a text toast after it, and a long
 * text toast it cancels (ADR 0200), and reports when each comes and goes.
 * crates/andruna-sysd/tests/toast_app.rs reads the reports and looks for
 * the view's color in the app's window. Last, its window has FLAG_SECURE for
 * a while: sysd takes no picture of it for a problem report (ADR 0261).
 */
public class MainActivity extends Activity {
    private static final int BACKGROUND = 0xFF202020;
    private static final int TOAST = 0xFFFF00FF;

    private boolean mStarted;

    private static void step(String line) {
        Log.w("ToastTest", "toast: " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(BACKGROUND);
        setContentView(v);
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (!mStarted) {
            mStarted = true;
            // After the first frames, so that the window is there.
            getWindow().getDecorView().postDelayed(this::show, 1000);
        }
    }

    @SuppressWarnings("deprecation")
    private void show() {
        View v = new View(this) {
            @Override
            protected void onMeasure(int width, int height) {
                setMeasuredDimension(200, 200);
            }
        };
        v.setBackgroundColor(TOAST);
        v.addOnAttachStateChangeListener(new View.OnAttachStateChangeListener() {
            @Override
            public void onViewAttachedToWindow(View view) {
                step("view shown");
            }

            @Override
            public void onViewDetachedFromWindow(View view) {
                step("view hidden");
            }
        });
        Toast custom = new Toast(this);
        custom.setView(v);
        custom.setGravity(Gravity.CENTER, 0, 0);
        custom.setDuration(Toast.LENGTH_SHORT);
        custom.show();

        Toast text = Toast.makeText(this, "Saved", Toast.LENGTH_SHORT);
        text.addCallback(new Toast.Callback() {
            @Override
            public void onToastShown() {
                step("text shown");
            }

            @Override
            public void onToastHidden() {
                step("text hidden");
                cancelled();
            }
        });
        text.show();
        step("queued");
    }

    private void secureForAWhile() {
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        getWindow().getDecorView().postDelayed(
                () -> getWindow().clearFlags(WindowManager.LayoutParams.FLAG_SECURE), 6000);
    }

    private void cancelled() {
        Toast t = Toast.makeText(this, "Cancelled", Toast.LENGTH_LONG);
        long[] shown = new long[1];
        t.addCallback(new Toast.Callback() {
            @Override
            public void onToastShown() {
                shown[0] = System.nanoTime();
                t.cancel();
            }

            @Override
            public void onToastHidden() {
                long ms = (System.nanoTime() - shown[0]) / 1_000_000;
                step(ms < 2000 ? "cancelled early" : "failed: hidden after " + ms + " ms");
                step("ready");
                secureForAWhile();
            }
        });
        t.show();
    }
}
