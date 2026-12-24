package org.andruna.window;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.ViewTreeObserver;
import android.widget.FrameLayout;
import android.widget.TextView;

/**
 * An activity with a window: a solid background and a centered TextView
 * with a Hebrew and an English line, drawn by HWUI into the app's task
 * window (crates/andruna-sysd/tests/window_activity.rs checks the
 * screenshot). Lifecycle steps and the first draw are reported on standard
 * output (which sysd logs) and in the log, with the process's uptime.
 */
public class MainActivity extends Activity {
    private static final String TAG = "WindowActivity";
    /** The background: a teal no theme uses, so a screenshot shows it is the app's. */
    public static final int BACKGROUND = 0xFF00897B;
    /**
     * The background after onConfigurationChanged (window_cc.apk): the
     * screenshot shows the callback ran.
     */
    public static final int BACKGROUND_CONFIGURED = 0xFF00695C;
    /**
     * The app's top bar, 24 dp high at the top of the content, padded by
     * the status bars' insets only, as an edge-to-edge app that uses
     * {@code statusBarsPadding} does: the screenshot shows it whole below
     * the window's title bar (ADR 0163).
     */
    public static final int TOP_BAR = 0xFFFFC107;
    public static final String TEXT = "שלום מאנדרונה\nHello from Andruna";
    /**
     * The status bar colors window_caption.apk sets (ADR 0166): the dark
     * one after the first draw, then the light and the dark one in turn
     * on each tap.
     */
    public static final int STATUS_DARK = 0xFF4A148C;
    public static final int STATUS_LIGHT = 0xFFFFE082;

    private boolean mDrawn;
    private FrameLayout mRoot;
    private android.view.View mDamage;

    private static void step(String name) {
        String line = "window: " + name + " at " + SystemClock.uptimeMillis() + " ms";
        System.out.println(line);
        System.out.flush();
        Log.i(TAG, line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        step("onCreate");
        sizes();
        FrameLayout root = new FrameLayout(this);
        mRoot = root;
        root.setBackgroundColor(BACKGROUND);
        TextView text = new TextView(this);
        text.setText(TEXT);
        text.setTextColor(Color.WHITE);
        text.setTextSize(TypedValue.COMPLEX_UNIT_DIP, 40);
        text.setGravity(Gravity.CENTER);
        root.addView(text, new FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT, Gravity.CENTER));
        // A small view in the bottom right corner, in the background's
        // color, repainted alone one frame after the first draw: HWUI then
        // redraws only its damaged region (the screenshot shows whether
        // the rest of the buffer kept the previous frame).
        mDamage = new android.view.View(this);
        mDamage.setBackgroundColor(BACKGROUND);
        int side = (int) TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, 24,
                getResources().getDisplayMetrics());
        root.addView(mDamage, new FrameLayout.LayoutParams(side, side,
                Gravity.BOTTOM | Gravity.END));
        // The window is edge to edge (target SDK 36): the content is padded
        // by the status bars' insets only (not the caption bar's or the
        // navigation bars'), as an app that uses statusBarsPadding does. On
        // Andruna the window is below the title bar and has no insets, so
        // the top bar starts right below the title bar (ADR 0163).
        android.view.View topBar = new android.view.View(this);
        topBar.setBackgroundColor(TOP_BAR);
        int barHeight = (int) TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, 24,
                getResources().getDisplayMetrics());
        root.addView(topBar, new FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,
                barHeight, Gravity.TOP));
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            android.graphics.Insets status =
                    insets.getInsets(android.view.WindowInsets.Type.statusBars());
            v.setPadding(status.left, status.top, status.right, status.bottom);
            // The insets the window reports, for the test to check (a
            // warning, so it reaches sysd's log at the default priority).
            Log.w(TAG, "window: insets status=" + status
                    + " navigation=" + insets.getInsets(
                            android.view.WindowInsets.Type.navigationBars())
                    + " caption=" + insets.getInsets(
                            android.view.WindowInsets.Type.captionBar())
                    + " system=" + insets.getInsets(
                            android.view.WindowInsets.Type.systemBars()));
            return android.view.WindowInsets.CONSUMED;
        });
        setContentView(root);
        root.getViewTreeObserver().addOnDrawListener(new ViewTreeObserver.OnDrawListener() {
            @Override
            public void onDraw() {
                if (!mDrawn) {
                    mDrawn = true;
                    step("first draw " + root.getWidth() + "x" + root.getHeight());
                    root.post(() -> mDamage.setBackground(
                            new android.graphics.drawable.ColorDrawable(BACKGROUND)));
                    if (showsDialog()) {
                        root.post(MainActivity.this::showDialog);
                    }
                    if (meta("org.andruna.window.caption")) {
                        root.post(() -> setStatus(STATUS_DARK));
                        root.setOnClickListener(v -> setStatus(
                                getWindow().getStatusBarColor() == STATUS_DARK
                                        ? STATUS_LIGHT : STATUS_DARK));
                    }
                }
            }
        });
    }

    /** window_dialog.apk's manifest asks for the dialog (meta-data). */
    private boolean showsDialog() {
        return meta("org.andruna.window.dialog");
    }

    /** A boolean meta-data value of the activity in its manifest. */
    private boolean meta(String name) {
        try {
            android.os.Bundle meta = getPackageManager().getActivityInfo(getComponentName(),
                    android.content.pm.PackageManager.GET_META_DATA).metaData;
            return meta != null && meta.getBoolean(name);
        } catch (android.content.pm.PackageManager.NameNotFoundException e) {
            return false;
        }
    }

    /** Sets the status bar color (window_caption.apk). */
    private void setStatus(int color) {
        getWindow().setStatusBarColor(color);
        step("status bar color " + Integer.toHexString(color));
    }

    /** A second window of the task: an AlertDialog over the activity. */
    private void showDialog() {
        new android.app.AlertDialog.Builder(this)
                .setTitle("Andruna")
                .setMessage("A dialog over the activity")
                .setPositiveButton("OK", (d, which) -> step("dialog OK"))
                .setOnDismissListener(d -> step("dialog dismissed"))
                .show();
        step("dialog shown");
    }

    /**
     * The size the application, not the activity, is told: its
     * configuration and the "real" display size, which code without an
     * activity at hand lays out by (ADR 0279).
     */
    @SuppressWarnings("deprecation")
    private void sizes() {
        android.content.res.Configuration app =
                getApplicationContext().getResources().getConfiguration();
        android.content.res.Configuration own = getResources().getConfiguration();
        android.util.DisplayMetrics real = new android.util.DisplayMetrics();
        ((android.view.WindowManager) getApplicationContext().getSystemService(WINDOW_SERVICE))
                .getDefaultDisplay().getRealMetrics(real);
        android.graphics.Rect window = getWindowManager().getCurrentWindowMetrics().getBounds();
        // A warning: sysd's log keeps those of an app.
        Log.w(TAG, "window: sizes application=" + app.screenWidthDp + "x" + app.screenHeightDp
                + " activity=" + own.screenWidthDp + "x" + own.screenHeightDp
                + " real=" + real.widthPixels + "x" + real.heightPixels
                + " window=" + window.width() + "x" + window.height() + " end");
    }

    @Override
    public void onConfigurationChanged(android.content.res.Configuration config) {
        super.onConfigurationChanged(config);
        sizes();
        // Only with the configChanges of window_cc.apk's manifest.
        step("onConfigurationChanged " + config.screenWidthDp + "x" + config.screenHeightDp
                + " dp");
        mRoot.setBackgroundColor(BACKGROUND_CONFIGURED);
    }

    @Override
    protected void onStart() {
        super.onStart();
        step("onStart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        step("onResume");
    }

    @Override
    protected void onPause() {
        super.onPause();
        step("onPause");
    }

    @Override
    protected void onStop() {
        super.onStop();
        step("onStop");
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        step("onDestroy");
    }
}
