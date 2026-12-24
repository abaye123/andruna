package org.andruna.typing;

import android.app.Dialog;
import android.content.Intent;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager.LayoutParams;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * A field at the end of the window and, above it, a row of words to tap that
 * ask for the keyboard in other ways or change what the window does for it.
 */
public final class MainActivity extends FieldActivity {
    public MainActivity() {
        super("main");
    }

    @Override
    void addTo(LinearLayout all, EditText field) {
        LinearLayout row = new LinearLayout(this);
        InputMethodManager imm = getSystemService(InputMethodManager.class);
        add(row, "resize", () -> getWindow().setSoftInputMode(LayoutParams.SOFT_INPUT_ADJUST_RESIZE));
        add(row, "pan", () -> getWindow().setSoftInputMode(LayoutParams.SOFT_INPUT_ADJUST_PAN));
        add(row, "nothing",
                () -> getWindow().setSoftInputMode(LayoutParams.SOFT_INPUT_ADJUST_NOTHING));
        add(row, "show", () -> field.getWindowInsetsController().show(WindowInsets.Type.ime()));
        add(row, "hide", () -> field.getWindowInsetsController().hide(WindowInsets.Type.ime()));
        add(row, "immhide", () -> imm.hideSoftInputFromWindow(field.getWindowToken(), 0));
        add(row, "dialog", this::dialog);
        add(row, "write", () -> startActivity(new Intent(this, WritingActivity.class)));
        add(row, "read", () -> startActivity(new Intent(this, ReadingActivity.class)));
        all.addView(row);
    }

    /** Not an AlertDialog: one without a field leaves the keyboard to the window below. */
    private void dialog() {
        TextView v = new TextView(this);
        v.setText("No field here");
        v.setPadding(60, 60, 60, 60);
        Dialog d = new Dialog(this);
        d.setContentView(v);
        d.setOnDismissListener(w -> say("dialog closed"));
        d.show();
    }

    private void add(LinearLayout row, String name, Runnable does) {
        TextView v = new TextView(this);
        v.setText(name);
        v.setTextSize(9);
        v.setPadding(0, 30, 0, 30);
        v.setOnClickListener(w -> {
            does.run();
            say("did " + name);
        });
        row.addView(v, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1));
        places(name, v);
    }
}
