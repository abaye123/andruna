package org.andruna.webview;

import android.app.Activity;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.print.PrintAttributes;
import android.print.PrintJob;
import android.print.PrintManager;
import android.webkit.WebView;
import android.webkit.WebViewClient;

/** Prints a page as apps do (ADR 0242): three sheets, each of one color. */
public class PrintActivity extends Activity {
    private static final String PAGE = "<!doctype html><style>@page{margin:0}body{margin:0}"
            + "div{height:100vh;break-after:page}div:last-child{break-after:auto}</style>"
            + "<div style='background:#f00'></div><div style='background:#0f0'></div>"
            + "<div style='background:#00f'></div>";

    private WebView mWeb;
    private boolean mPrinted;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mWeb = new WebView(this);
        setContentView(mWeb);
        mWeb.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                if (!mPrinted) {
                    mPrinted = true;
                    PrintJob job = getSystemService(PrintManager.class).print("sheets",
                            view.createPrintDocumentAdapter("sheets"),
                            new PrintAttributes.Builder().build());
                    follow(new Handler(Looper.getMainLooper()), job);
                }
            }
        });
        mWeb.loadData(PAGE.replace("#", "%23"), "text/html", "utf-8");
    }

    private static void follow(Handler handler, PrintJob job) {
        if (job.isCompleted() || job.isFailed() || job.isCancelled()) {
            MainActivity.report("print-done completed=" + job.isCompleted());
        } else {
            handler.postDelayed(() -> follow(handler, job), 50);
        }
    }
}
