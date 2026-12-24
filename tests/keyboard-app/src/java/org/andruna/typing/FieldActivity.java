package org.andruna.typing;

import android.app.Activity;
import android.os.Bundle;
import android.text.Editable;
import android.text.TextWatcher;
import android.util.Log;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.widget.EditText;
import android.widget.LinearLayout;

import java.util.LinkedHashMap;
import java.util.Map;

/**
 * A text field at the end of the window. Says, whenever it changes: the
 * {@code ime()} insets and whether the keyboard is visible, the height of the
 * content and where the field is in the window, and the text (as hex code
 * points).
 */
abstract class FieldActivity extends Activity {
    private final String mName;
    private final Map<String, View> mPlaces = new LinkedHashMap<>();
    private String mSaid = "";
    private boolean mPlaced;

    FieldActivity(String name) {
        mName = name;
    }

    void say(String what) {
        Log.w("Typing", "typing: " + mName + " " + what);
    }

    void places(String name, View v) {
        mPlaces.put(name, v);
    }

    void addTo(LinearLayout all, EditText field) {
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout all = new LinearLayout(this);
        all.setOrientation(LinearLayout.VERTICAL);
        EditText field = new EditText(this);
        field.setSingleLine();
        addTo(all, field);
        all.addView(new View(this),
                new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1));
        all.addView(field, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT));
        places("field", field);
        setContentView(all);
        if (!mName.equals("main")) {
            field.requestFocus();
        }
        field.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {
            }

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
            }

            @Override
            public void afterTextChanged(Editable s) {
                StringBuilder b = new StringBuilder("text");
                s.toString().codePoints().forEach(c -> b.append(' ')
                        .append(Integer.toHexString(c)));
                say(b.toString());
            }
        });
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((v, insets) -> {
            say("insets " + insets.isVisible(WindowInsets.Type.ime()) + " "
                    + insets.getInsets(WindowInsets.Type.ime()).bottom);
            return v.onApplyWindowInsets(insets);
        });
        decor.getViewTreeObserver().addOnPreDrawListener(() -> {
            place(all, field);
            return true;
        });
    }

    private void place(View all, View field) {
        int[] at = new int[2];
        if (!mPlaced) {
            mPlaced = true;
            for (Map.Entry<String, View> p : mPlaces.entrySet()) {
                View v = p.getValue();
                v.getLocationInWindow(at);
                say("place " + p.getKey() + " " + at[0] + " " + at[1] + " " + v.getWidth() + " "
                        + v.getHeight());
            }
        }
        field.getLocationInWindow(at);
        String now = "height " + all.getHeight() + " end " + (at[1] + field.getHeight());
        if (!now.equals(mSaid)) {
            mSaid = now;
            say(now);
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        say("destroyed");
    }
}
