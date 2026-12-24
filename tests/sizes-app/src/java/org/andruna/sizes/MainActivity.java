package org.andruna.sizes;

import android.app.Activity;
import android.app.Dialog;
import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Rect;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.FrameLayout;
import android.widget.PopupMenu;
import android.widget.PopupWindow;
import android.widget.Spinner;

/**
 * Reports its size, where its views are on the screen and the touches they
 * get. The keys open what lies over an activity, at the window's right and
 * bottom edge: D a dialog, P a popup window, S a drop-down list, M a menu.
 * O opens another window, C closes this one, F keeps the process, B
 * starts the one without a window. H lays a view over the activity that
 * hands each touch to the view whose place on the screen holds the
 * touch's place in the window, as libraries written for phones do. A click
 * on the black corner opens the dialog too. It also reports whether the
 * window is in touch mode, and which view has the focus.
 */
public class MainActivity extends Activity {
    private FrameLayout mRoot;
    private View mAnchor;
    private Spinner mSpinner;

    String name() {
        return "main";
    }

    private void report(String what) {
        App.report(name() + " " + what);
    }

    /** A view that reports where it is, once laid out, and each touch down. */
    private final class Reporter extends View {
        private final String mName;
        private String mLast = "";

        Reporter(Context c, String name, int color) {
            super(c);
            mName = name;
            setBackgroundColor(color);
            getViewTreeObserver().addOnTouchModeChangeListener(
                    in -> report(mName + " now in touch mode " + in));
            getViewTreeObserver().addOnPreDrawListener(() -> {
                String at = place();
                if (!at.equals(mLast)) {
                    mLast = at;
                    report(mName + " at " + at);
                    report(mName + " drawn in touch mode " + isInTouchMode());
                }
                return true;
            });
        }

        private String place() {
            int[] at = new int[2];
            getLocationOnScreen(at);
            return at[0] + " " + at[1] + " " + getWidth() + " " + getHeight();
        }

        @Override
        public boolean onTouchEvent(MotionEvent e) {
            if (e.getActionMasked() == MotionEvent.ACTION_DOWN) {
                report(mName + " touch " + Math.round(e.getX()) + " " + Math.round(e.getY())
                        + " " + Math.round(e.getRawX()) + " " + Math.round(e.getRawY())
                        + " " + place());
            }
            return true;
        }
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private String sizes() {
        Rect max = getWindowManager().getMaximumWindowMetrics().getBounds();
        return App.of(getResources().getConfiguration()) + " max " + max.width() + "x"
                + max.height() + " " + ((App) getApplication()).sizes();
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        FrameLayout root = new FrameLayout(this);
        mRoot = root;
        root.getViewTreeObserver().addOnGlobalFocusChangeListener((was, now) ->
                report("focused " + (now == null ? "none" : now.getClass().getSimpleName())));
        root.addView(new Reporter(this, "root", 0xff00897b));
        mSpinner = new Spinner(this);
        mSpinner.setAdapter(new ArrayAdapter<>(this,
                android.R.layout.simple_spinner_dropdown_item,
                new String[] {"Entry 0", "Entry 1", "Entry 2", "Entry 3"}));
        mSpinner.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override
            public void onItemSelected(AdapterView<?> p, View v, int at, long id) {
                report("spinner " + at);
            }

            @Override
            public void onNothingSelected(AdapterView<?> p) {}
        });
        int edge = Gravity.BOTTOM | Gravity.RIGHT;
        root.addView(mSpinner, new FrameLayout.LayoutParams(dp(140), dp(48), edge));
        mAnchor = new View(this);
        mAnchor.setBackgroundColor(Color.BLACK);
        mAnchor.setOnClickListener(v -> dialog());
        root.addView(mAnchor, new FrameLayout.LayoutParams(dp(16), dp(16), edge));
        setContentView(root);
        report("created " + sizes());
    }

    @Override
    public void onConfigurationChanged(Configuration c) {
        super.onConfigurationChanged(c);
        report("changed " + sizes());
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("resumed");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        report("destroyed");
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        report("focus " + focus);
    }

    private void dialog() {
        Dialog d = new Dialog(this);
        d.requestWindowFeature(Window.FEATURE_NO_TITLE);
        d.setContentView(new Reporter(this, "dialog", 0xffc2185b));
        Window w = d.getWindow();
        w.setBackgroundDrawable(new ColorDrawable(Color.WHITE));
        w.setGravity(Gravity.BOTTOM | Gravity.RIGHT);
        w.setLayout(dp(160), dp(120));
        d.show();
    }

    /** The view under the one that hands touches on, by its place on the screen. */
    private String under(float x, float y) {
        int[] at = new int[2];
        for (int i = mRoot.getChildCount() - 2; i >= 0; i--) {
            View v = mRoot.getChildAt(i);
            v.getLocationOnScreen(at);
            if (x >= at[0] && y >= at[1] && x < at[0] + v.getWidth()
                    && y < at[1] + v.getHeight()) {
                return v.getClass().getSimpleName();
            }
        }
        return "nothing";
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        switch (code) {
            case KeyEvent.KEYCODE_D:
                dialog();
                return true;
            case KeyEvent.KEYCODE_H: {
                View over = new View(this);
                over.setOnTouchListener((v, m) -> {
                    if (m.getActionMasked() == MotionEvent.ACTION_DOWN) {
                        report("handed to " + under(m.getX(), m.getY()));
                    }
                    return true;
                });
                mRoot.addView(over);
                over.post(() -> report("covered"));
                return true;
            }
            case KeyEvent.KEYCODE_P: {
                PopupWindow p = new PopupWindow(new Reporter(this, "popup", 0xff303f9f),
                        dp(160), dp(120), true);
                p.showAsDropDown(mAnchor);
                return true;
            }
            case KeyEvent.KEYCODE_S:
                mSpinner.performClick();
                return true;
            case KeyEvent.KEYCODE_M: {
                PopupMenu m = new PopupMenu(this, mAnchor);
                for (int i = 0; i < 4; i++) {
                    m.getMenu().add(0, i, i, "Choice " + i);
                }
                m.setOnMenuItemClickListener(i -> {
                    report("menu " + i.getItemId());
                    return true;
                });
                m.show();
                return true;
            }
            case KeyEvent.KEYCODE_O:
                startActivity(new Intent(this, OtherActivity.class));
                return true;
            case KeyEvent.KEYCODE_C:
                finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_F:
                startForegroundService(new Intent(this, MainService.class));
                return true;
            case KeyEvent.KEYCODE_B:
                startForegroundService(new Intent(this, SideService.class));
                return true;
            default:
                return super.onKeyDown(code, e);
        }
    }
}
