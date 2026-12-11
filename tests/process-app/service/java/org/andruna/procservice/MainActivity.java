package org.andruna.procservice;

import android.app.Activity;
import android.os.Bundle;
import android.os.Process;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.KeyEvent;
import android.view.ViewGroup;
import android.webkit.JavascriptInterface;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;
import android.widget.LinearLayout;

/**
 * Reports the service's count and its process, then what reaches it: the
 * focus, the text of a field, the clicks on a page. F5 finishes it.
 *
 * <p>Every second instance shows the same WebView, which the process keeps
 * while it has no window; the others make one of their own and destroy it.
 */
public class MainActivity extends Activity {
    private static int sInstances;
    private static WebView sKept;

    private final boolean mKeeps = sInstances++ % 2 == 1;
    private LinearLayout mLayout;
    private WebView mWeb;

    /** The page's side of the app. */
    static final class Page {
        @JavascriptInterface
        public void clicked(int times) {
            CounterService.report("page clicked " + times);
        }
    }

    private WebView page(android.content.Context c) {
        WebView w = new WebView(c);
        w.getSettings().setJavaScriptEnabled(true);
        w.addJavascriptInterface(new Page(), "app");
        w.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView v, String url) {
                CounterService.report("page ready");
            }
        });
        w.loadDataWithBaseURL("https://page.invalid/",
                "<body style='margin:0;background:#0a7'><script>var n=0;"
                        + "onclick=function(){app.clicked(++n)}</script></body>",
                "text/html", "utf-8", null);
        return w;
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mLayout = new LinearLayout(this);
        mLayout.setOrientation(LinearLayout.VERTICAL);
        EditText field = new EditText(this);
        field.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {}

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {}

            @Override
            public void afterTextChanged(Editable s) {
                CounterService.report("text " + s);
            }
        });
        mLayout.addView(field);
        if (mKeeps && sKept != null) {
            mWeb = sKept;
            CounterService.report("page ready");
        } else {
            mWeb = page(mKeeps ? getApplicationContext() : this);
            if (mKeeps) {
                sKept = mWeb;
            }
        }
        mLayout.addView(mWeb, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1));
        setContentView(mLayout);
        field.requestFocus();
        CounterService.report("activity in " + Process.myPid() + " sees "
                + CounterService.sCount);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        CounterService.report("focus " + focus);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        if (e.getKeyCode() == KeyEvent.KEYCODE_F5) {
            if (e.getAction() == KeyEvent.ACTION_DOWN) {
                finish();
            }
            return true;
        }
        return super.dispatchKeyEvent(e);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        mLayout.removeView(mWeb);
        if (!mKeeps) {
            mWeb.destroy();
        }
        CounterService.report("activity destroyed");
    }
}
