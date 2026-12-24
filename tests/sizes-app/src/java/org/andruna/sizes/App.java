package org.andruna.sizes;

import android.app.Application;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Handler;
import android.os.Looper;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.WindowManager;

/**
 * Reports what the process, not an activity, is told of its size: at its
 * start and whenever that changes, one line each. A size is
 * {@code <width dp>x<height dp>@<density>}.
 */
public class App extends Application {
    private static final long LOOK_MS = 20;

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private String mLast = "";

    static void report(String what) {
        // A warning: sysd's log keeps those of an app.
        Log.w("Sizes", "sizes: " + what);
    }

    static String of(Configuration c) {
        return c.screenWidthDp + "x" + c.screenHeightDp + "@" + c.densityDpi;
    }

    /** The application's and the system's resources, and the "real" display size in pixels. */
    @SuppressWarnings("deprecation")
    String sizes() {
        DisplayMetrics real = new DisplayMetrics();
        ((WindowManager) getSystemService(WINDOW_SERVICE)).getDefaultDisplay()
                .getRealMetrics(real);
        return "app " + of(getResources().getConfiguration())
                + " system " + of(Resources.getSystem().getConfiguration())
                + " real " + real.widthPixels + "x" + real.heightPixels;
    }

    private void look() {
        String now = sizes();
        if (!now.equals(mLast)) {
            mLast = now;
            report(getProcessName().endsWith(":side") ? "side " + now : "process " + now);
        }
        mHandler.postDelayed(this::look, LOOK_MS);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        look();
    }

    @Override
    public void onConfigurationChanged(Configuration c) {
        super.onConfigurationChanged(c);
        report("callback " + of(c) + " " + sizes());
    }

    /** Keeps {@code s} running without a window. */
    static void foreground(Service s) {
        s.getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel("c", "Sizes", NotificationManager.IMPORTANCE_LOW));
        s.startForeground(1, new Notification.Builder(s, "c")
                .setSmallIcon(android.R.drawable.ic_menu_edit).setContentTitle("Sizes").build());
    }
}
