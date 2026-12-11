package org.andruna.server;

import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.res.ApkAssets;
import android.content.res.AssetManager;
import android.content.res.Resources;
import android.content.res.TypedArray;
import android.util.Slog;

import java.io.IOException;

/**
 * Whether what is below an activity shows through it: its theme's
 * {@code windowIsTranslucent} and {@code windowIsFloating}, read from the
 * app's own resources, as ActivityRecord reads them. An activity below a
 * translucent one stays visible (paused), one below an opaque one stops.
 */
final class Translucency {
    private static final String TAG = "AndrunaTranslucency";

    private Translucency() {}

    /** Whether {@code info}'s theme covers what is below; true when it cannot be read. */
    static boolean opaque(ActivityInfo info) {
        int theme = info.getThemeResource();
        ApplicationInfo app = info.applicationInfo;
        if (theme == 0 || app == null || app.sourceDir == null) {
            // Android's default theme is opaque.
            return true;
        }
        try {
            AssetManager.Builder b = new AssetManager.Builder()
                    .addApkAssets(ApkAssets.loadFromPath(app.sourceDir));
            if (app.splitSourceDirs != null) {
                for (String split : app.splitSourceDirs) {
                    b.addApkAssets(ApkAssets.loadFromPath(split));
                }
            }
            Resources system = Resources.getSystem();
            Resources.Theme t = new Resources(b.build(), system.getDisplayMetrics(),
                    system.getConfiguration()).newTheme();
            t.applyStyle(theme, true);
            TypedArray a = t.obtainStyledAttributes(com.android.internal.R.styleable.Window);
            try {
                return !ActivityInfo.isTranslucentOrFloating(a);
            } finally {
                a.recycle();
            }
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "cannot read the theme of " + info.packageName + "/" + info.name, e);
            return true;
        }
    }
}
