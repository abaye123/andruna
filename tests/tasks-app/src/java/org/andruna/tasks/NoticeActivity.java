package org.andruna.tasks;

import android.app.Dialog;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;

/**
 * A green screen that shows a blue dialog at its bottom, 200 px high and as
 * wide as the screen, in onCreate: before its own window is there. The
 * dialog's keys but Back are the screen's.
 */
public final class NoticeActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        ((ViewGroup) findViewById(android.R.id.content)).getChildAt(0)
                .setBackgroundColor(Color.GREEN);
        showDialog(this);
    }

    /** The blue dialog, for {@code screen}. */
    static void showDialog(Base screen) {
        Dialog d = new Dialog(screen);
        d.requestWindowFeature(Window.FEATURE_NO_TITLE);
        d.setContentView(new View(screen));
        d.setOnKeyListener((x, code, e) -> code != KeyEvent.KEYCODE_BACK
                && e.getAction() == KeyEvent.ACTION_DOWN && screen.onKeyDown(code, e));
        Window w = d.getWindow();
        w.setBackgroundDrawable(new ColorDrawable(Color.BLUE));
        w.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        w.setGravity(Gravity.BOTTOM);
        w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, 200);
        d.show();
    }
}
