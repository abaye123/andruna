package org.andruna.screenreader;

import android.app.Activity;
import android.app.AlertDialog;
import android.os.Bundle;
import android.os.Process;
import android.os.SystemClock;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.util.Log;
import android.view.View;
import android.view.ViewGroup;
import android.view.accessibility.AccessibilityManager;
import android.widget.Button;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.RadioButton;
import android.widget.RadioGroup;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.TextView;

/** Views of every kind; what is done to them is reported on the log. */
public final class MainActivity extends Activity {
    private LinearLayout mList;
    private AccessibilityManager mManager;
    private int mPressed;

    static void say(String what) {
        Log.w("ScreenReader", "a11y: " + what);
    }

    private void state(String when) {
        say(when + " enabled " + mManager.isEnabled() + " touch "
                + mManager.isTouchExplorationEnabled() + " services "
                + mManager.getEnabledAccessibilityServiceList(-1).size());
    }

    private <T extends View> T add(T v) {
        mList.addView(v, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT));
        return v;
    }

    private void button(String text, Runnable r) {
        Button b = add(new Button(this));
        b.setAllCaps(false);
        b.setText(text);
        b.setOnClickListener(v -> r.run());
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mManager = getSystemService(AccessibilityManager.class);
        state("start");
        mManager.addAccessibilityStateChangeListener(on -> state("changed"));
        mList = new LinearLayout(this);
        mList.setOrientation(LinearLayout.VERTICAL);
        ScrollView scroll = new ScrollView(this);
        scroll.setOnScrollChangeListener((v, x, y, ox, oy) -> {
            if (oy == 0) {
                say("scrolled");
            }
        });
        scroll.addView(mList);

        TextView title = add(new TextView(this));
        title.setText("כותרת Title");
        title.setAccessibilityHeading(true);
        TextView status = new TextView(this);
        status.setText("Nothing yet");
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        button("Press", () -> {
            say("pressed " + ++mPressed);
            status.setText("Pressed " + mPressed);
        });
        add(status);
        button("Dialog", () -> new AlertDialog.Builder(this).setTitle("Question")
                .setMessage("Really?").setPositiveButton("Yes", (d, w) -> say("yes")).show());
        button("Announce", () -> status.announceForAccessibility("Announced"));

        // Told to assistive technology only: by the mark of the view above,
        // and by the filter against touches through another window.
        LinearLayout vault = add(new LinearLayout(this));
        vault.setAccessibilityDataSensitive(View.ACCESSIBILITY_DATA_SENSITIVE_YES);
        TextView marked = new TextView(this);
        marked.setText("Marked");
        vault.addView(marked);
        TextView filtered = add(new TextView(this));
        filtered.setText("Filtered");
        filtered.setFilterTouchesWhenObscured(true);
        button("Tell", () -> {
            marked.announceForAccessibility("From marked");
            filtered.announceForAccessibility("From filtered");
            status.announceForAccessibility("From all");
        });

        EditText name = add(new EditText(this));
        name.setHint("Your name");
        name.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int a, int b, int c) {
            }

            @Override
            public void onTextChanged(CharSequence s, int a, int b, int c) {
            }

            @Override
            public void afterTextChanged(Editable s) {
                say("text " + s);
            }
        });
        name.setOnFocusChangeListener((v, on) -> say("name focused " + on));
        TextView label = add(new TextView(this));
        label.setText("City");
        EditText city = add(new EditText(this));
        city.setId(View.generateViewId());
        label.setLabelFor(city.getId());
        EditText secret = add(new EditText(this));
        secret.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        secret.setHint("Password");
        secret.setText("made-up");
        CheckBox agree = add(new CheckBox(this));
        agree.setText("Agree");
        agree.setOnCheckedChangeListener((v, on) -> say("agree " + on));
        RadioGroup group = add(new RadioGroup(this));
        for (String s : new String[] {"Red", "Blue"}) {
            RadioButton r = new RadioButton(this);
            r.setText(s);
            r.setOnCheckedChangeListener((v, on) -> say(s + " " + on));
            group.addView(r);
        }
        SeekBar volume = add(new SeekBar(this));
        volume.setContentDescription("Volume");
        volume.setMax(10);
        volume.setProgress(3);
        volume.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar s, int v, boolean user) {
                say("volume " + v);
            }

            @Override
            public void onStartTrackingTouch(SeekBar s) {
            }

            @Override
            public void onStopTrackingTouch(SeekBar s) {
            }
        });
        mList.addView(new DrawnView(this), new LinearLayout.LayoutParams(300, 90));
        LiarView liar = new LiarView(this);
        mList.addView(liar, new LinearLayout.LayoutParams(300, 90));
        button("Lie", liar::lie);
        button("Hang", () -> {
            say("hangs");
            SystemClock.sleep(6_000);
            say("goes on");
        });
        button("End", () -> Process.killProcess(Process.myPid()));
        button("Many", () -> {
            for (int i = 0; i < 1500; i++) {
                add(new TextView(this)).setText("Row " + i);
            }
            say("many");
        });
        button("Empty", () -> {
            setContentView(new View(this));
            say("empty");
        });
        setContentView(scroll);
    }
}
