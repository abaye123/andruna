package org.andruna.webview;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.webkit.ConsoleMessage;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import android.webkit.WebViewClient;

/**
 * A WebView whose page is one big button that reports every press on it,
 * as an in-app dialog's close button does. The WebView test
 * (crates/andruna-sysd/tests/webview_activity.rs) clicks it in the page's
 * own window: the press must reach the page (pointerdown, mousedown, click)
 * when the app process owns its task window (ADR 0172).
 */
public class ClickActivity extends Activity {
    static void report(String s) {
        Log.w("WebViewTest", "webview: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        WebView web = new WebView(this);
        web.getSettings().setJavaScriptEnabled(true);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                report("click-finished " + url);
            }
        });
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage m) {
                report("click-console " + m.message());
                return true;
            }
        });
        setContentView(web);
        web.loadDataWithBaseURL("file:///android_asset/", "<html><body style='margin:0'>"
                + "<button id='b' style='width:100vw;height:100vh;font-size:48px;"
                + "background:rgb(51,204,51);border:0'>X</button>"
                + "<script>for (const t of ['pointerdown','mousedown','pointerup','mouseup','click'])"
                + " b.addEventListener(t, e => console.log('press ' + t + ' '"
                + " + (e.pointerType || '-'))); console.log('press ready');</script>"
                + "</body></html>", "text/html", "utf-8", null);
        report("click-created");
    }
}
