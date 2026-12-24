package org.andruna.remoteother;

import android.app.Activity;
import android.webkit.WebView;
import android.webkit.WebViewClient;

/**
 * A web view of an activity. The app targets API 27, where processes may
 * share the data directory, and with it the browser.
 */
class Web {
    private final WebView mView;

    Web(Activity a) {
        mView = new WebView(a);
        mView.getSettings().setJavaScriptEnabled(true);
        mView.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView v, String url) {
                OtherService.report("web loaded");
            }
        });
        a.setContentView(mView);
        mView.loadData("<p>page</p>", "text/html", null);
    }

    void ask() {
        mView.evaluateJavascript("6 * 7", r -> OtherService.report("web says " + r));
    }
}
