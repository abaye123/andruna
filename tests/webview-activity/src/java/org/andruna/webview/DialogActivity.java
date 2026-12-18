package org.andruna.webview;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * webview_dialog.apk (org.andruna.webview.dialog): a teal activity that
 * shows a promotional-banner-like dialog after its first draw. The dialog
 * window dims what is below it (FLAG_DIM_BEHIND, dimAmount 0.6) and holds
 * a WebView with a transparent background (a transparent page with an
 * orange block below a strip that shows the dialog's purple panel) with a
 * red close button drawn over its top right corner, a transparent layer
 * over the whole page (a transparent touch catcher and an empty label in a
 * transparent container) that must not hide the page, and an image (a
 * blue bitmap) below it. The activity
 * handles size changes itself, so the same dialog stays through a resize
 * and a maximize and the window manager lays it out again. Reports go to
 * the log at warning level ("webview: ..."), as MainActivity's do; the
 * test is in crates/andruna-sysd/tests/webview_activity.rs.
 */
public class DialogActivity extends Activity {
    static final int BACKGROUND = 0xFF00897B;
    static final int CLOSE = 0xFFE53935;
    static final int IMAGE = 0xFF1E88E5;
    /** The dialog's own background, shown through the page's transparent
     *  top strip. */
    static final int PANEL = 0xFF8E24AA;
    /** A transparent page (the WebView's background is transparent) with
     *  an orange block below a 24 px strip. */
    static final String PAGE = "<html><body style='margin:0;background:transparent'>"
            + "<div style='margin-top:24px;height:calc(100vh - 24px);background:#ff8800'>"
            + "</div></body></html>";

    private WebView mWeb;
    private View mClose;
    private ImageView mImage;

    static void report(String s) {
        Log.w("WebViewTest", "webview: " + s);
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View root = new View(this);
        root.setBackgroundColor(BACKGROUND);
        setContentView(root);
        root.post(this::showBanner);
    }

    private void showBanner() {
        Dialog d = new Dialog(this);
        d.requestWindowFeature(Window.FEATURE_NO_TITLE);
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setBackgroundColor(PANEL);
        FrameLayout top = new FrameLayout(this);
        mWeb = new WebView(this);
        mWeb.setBackgroundColor(Color.TRANSPARENT);
        mWeb.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView v, String url) {
                report("dialog-web finished");
                where();
            }
        });
        top.addView(mWeb, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        // The close button over the page's top right corner.
        mClose = new View(this);
        mClose.setBackgroundColor(CLOSE);
        top.addView(mClose, new FrameLayout.LayoutParams(dp(32), dp(32),
                Gravity.TOP | Gravity.RIGHT));
        // A transparent layer over the whole page, as apps lay one for
        // touches or empty labels: it draws nothing, so the page shows
        // through it (it must not cut the WebView's window).
        FrameLayout layer = new FrameLayout(this);
        layer.setBackground(new ColorDrawable(Color.TRANSPARENT));
        View catcher = new View(this);
        catcher.setBackgroundColor(Color.TRANSPARENT);
        layer.addView(catcher, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        layer.addView(new TextView(this), new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(120), Gravity.BOTTOM));
        top.addView(layer, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        content.addView(top, new LinearLayout.LayoutParams(dp(300), dp(200)));
        mImage = new ImageView(this);
        Bitmap b = Bitmap.createBitmap(dp(300), dp(60), Bitmap.Config.ARGB_8888);
        b.eraseColor(IMAGE);
        mImage.setImageBitmap(b);
        content.addView(mImage, new LinearLayout.LayoutParams(dp(300), dp(60)));
        d.setContentView(content);
        Window w = d.getWindow();
        w.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        w.addFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        w.setDimAmount(0.6f);
        w.setLayout(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        d.setOnShowListener(x -> report("dialog-web shown"));
        d.show();
        mWeb.loadDataWithBaseURL(null, PAGE, "text/html", "utf-8", null);
        content.addOnLayoutChangeListener((v, l, t, r, bt, ol, ot, or, ob) -> where());
    }

    /** Where the WebView, the close button and the image are, relative to
     *  the activity's window (the task window's app area). */
    private void where() {
        int[] a = new int[2];
        getWindow().getDecorView().getLocationOnScreen(a);
        report("dialog-web at " + place(mWeb, a) + " close " + place(mClose, a)
                + " image " + place(mImage, a));
    }

    private static String place(View v, int[] origin) {
        int[] p = new int[2];
        v.getLocationOnScreen(p);
        return (p[0] - origin[0]) + "," + (p[1] - origin[1]) + "," + v.getWidth() + ","
                + v.getHeight();
    }

    @Override
    protected void onDestroy() {
        if (mWeb != null) mWeb.destroy();
        super.onDestroy();
    }
}
