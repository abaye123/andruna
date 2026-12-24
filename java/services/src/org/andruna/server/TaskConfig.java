package org.andruna.server;

import android.app.WindowConfiguration;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.view.Surface;

/**
 * The configuration of a package's task window as the compositor computed
 * it (sysd's {@code task-config} line, ADR 0088): what the activity's
 * override configuration holds on top of the display's global
 * configuration.
 */
public final class TaskConfig {
    /** {@code ActivityInfo.CONFIG_*} bits the compositor saw change. */
    public final int changes;
    public final int densityDpi;
    public final int screenWidthDp;
    public final int screenHeightDp;
    public final int smallestScreenWidthDp;
    public final int orientation;
    public final int screenLayout;
    public final int uiMode;
    public final int touchscreen;
    public final int keyboard;
    public final int keyboardHidden;
    public final int hardKeyboardHidden;
    public final int navigation;
    public final int navigationHidden;
    public final float fontScale;
    /** The window on its monitor, in pixels. */
    public final Rect bounds;
    /** Where the app draws (the content area), in pixels. */
    public final Rect appBounds;
    /** The largest the app may take its display for: its window (ADR 0279). */
    public final Rect maxBounds;
    public final int windowingMode;
    /**
     * The configuration's sequence number, increasing with each task
     * configuration this process reads, as WindowManagerService numbers the
     * configurations it sends: ActivityThread drops an activity
     * configuration that is not newer than one it holds (a resize's
     * IWindow.resized and its ActivityConfigurationChangeItem carry the same
     * one).
     */
    public final int seq;

    private static final java.util.concurrent.atomic.AtomicInteger sSeq =
            new java.util.concurrent.atomic.AtomicInteger(1);

    TaskConfig(int changes, int densityDpi, int screenWidthDp, int screenHeightDp,
            int smallestScreenWidthDp, int orientation, int screenLayout, int uiMode,
            int touchscreen, int keyboard, int keyboardHidden, int hardKeyboardHidden,
            int navigation, int navigationHidden, float fontScale, Rect bounds, Rect appBounds,
            Rect maxBounds, int windowingMode) {
        this.seq = sSeq.incrementAndGet();
        this.changes = changes;
        this.densityDpi = densityDpi;
        this.screenWidthDp = screenWidthDp;
        this.screenHeightDp = screenHeightDp;
        this.smallestScreenWidthDp = smallestScreenWidthDp;
        this.orientation = orientation;
        this.screenLayout = screenLayout;
        this.uiMode = uiMode;
        this.touchscreen = touchscreen;
        this.keyboard = keyboard;
        this.keyboardHidden = keyboardHidden;
        this.hardKeyboardHidden = hardKeyboardHidden;
        this.navigation = navigation;
        this.navigationHidden = navigationHidden;
        this.fontScale = fontScale;
        this.bounds = bounds;
        this.appBounds = appBounds;
        this.maxBounds = maxBounds;
        this.windowingMode = windowingMode;
    }

    private static Rect rect(String s) {
        String[] v = s.split(",");
        if (v.length != 4) {
            throw new NumberFormatException("not a rectangle: " + s);
        }
        return new Rect(Integer.parseInt(v[0]), Integer.parseInt(v[1]), Integer.parseInt(v[2]),
                Integer.parseInt(v[3]));
    }

    /**
     * Parses the words after {@code task-config <package>}; throws
     * NumberFormatException for a malformed line.
     */
    public static TaskConfig parse(String[] w, int at) {
        if (w.length - at != 19) {
            throw new NumberFormatException("task-config needs 19 values");
        }
        int i = at;
        TaskConfig c = new TaskConfig(Integer.parseInt(w[i++]), Integer.parseInt(w[i++]),
                Integer.parseInt(w[i++]), Integer.parseInt(w[i++]), Integer.parseInt(w[i++]),
                Integer.parseInt(w[i++]), Integer.parseInt(w[i++]), Integer.parseInt(w[i++]),
                Integer.parseInt(w[i++]), Integer.parseInt(w[i++]), Integer.parseInt(w[i++]),
                Integer.parseInt(w[i++]), Integer.parseInt(w[i++]), Integer.parseInt(w[i++]),
                Float.parseFloat(w[i++]), rect(w[i++]), rect(w[i++]), rect(w[i++]),
                Integer.parseInt(w[i]));
        sLastUiMode = c.uiMode;
        return c;
    }

    private static volatile int sLastUiMode =
            Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_NO;

    /**
     * The {@code uiMode} of the last task configuration sysd sent: its night
     * bits follow Windows' app theme (the {@code uimode} service, ADR 0139).
     */
    static int lastUiMode() {
        return sLastUiMode;
    }

    /**
     * The activity's override configuration: the fields the window owns,
     * everything else undefined so that the global configuration shows
     * through (as WindowManager's merged override configuration).
     */
    public Configuration overrideConfiguration() {
        Configuration c = new Configuration();
        c.unset();
        c.densityDpi = densityDpi;
        c.screenWidthDp = screenWidthDp;
        c.screenHeightDp = screenHeightDp;
        c.smallestScreenWidthDp = smallestScreenWidthDp;
        c.orientation = orientation;
        // The layout direction is the global configuration's (it follows
        // the system locales); the window owns the size bits.
        c.screenLayout = screenLayout & ~Configuration.SCREENLAYOUT_LAYOUTDIR_MASK;
        c.uiMode = uiMode;
        c.touchscreen = touchscreen;
        c.keyboard = keyboard;
        c.keyboardHidden = keyboardHidden;
        c.hardKeyboardHidden = hardKeyboardHidden;
        c.navigation = navigation;
        c.navigationHidden = navigationHidden;
        c.fontScale = fontScale;
        WindowConfiguration wc = c.windowConfiguration;
        wc.setBounds(bounds);
        wc.setAppBounds(appBounds);
        wc.setMaxBounds(maxBounds);
        wc.setWindowingMode(windowingMode);
        wc.setDisplayRotation(Surface.ROTATION_0);
        c.seq = seq;
        return c;
    }

    /** The activity's full configuration: {@code global} with the override. */
    public Configuration merged(Configuration global) {
        Configuration c = new Configuration(global);
        c.updateFrom(overrideConfiguration());
        return c;
    }
}
