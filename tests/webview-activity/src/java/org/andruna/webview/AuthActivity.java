package org.andruna.webview;

import android.app.Activity;
import android.net.http.SslError;
import android.os.Bundle;
import android.webkit.ClientCertRequest;
import android.webkit.HttpAuthHandler;
import android.webkit.SslErrorHandler;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.webkit.WebViewDatabase;

import java.security.Principal;

/**
 * What a page's server asks of the browser, answered by the app (ADR
 * 0214), against the app's own servers (AuthServers): a navigation that
 * becomes a download (DownloadListener, no error), HTTP Basic
 * authentication (canceled: the 401 page; then the credentials the app
 * stored in WebViewDatabase), a certificate WebView2 does not trust
 * (canceled: no error; then proceed) and a client certificate request
 * (canceled: the page loads without one). Every callback is reported as
 * MainActivity reports them ("webview: auth-...").
 */
public class AuthActivity extends Activity {
    private WebView mWeb;
    private String mHttp;
    private String mTls;
    private int mAuthAsked;
    private int mSslAsked;
    private boolean mDownloaded;
    /** The steps done: start, download, 401 page, signed in, TLS page. */
    private int mStep;

    private static void report(String s) {
        MainActivity.report(s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mWeb = new WebView(this);
        setContentView(mWeb);
        mWeb.setDownloadListener((url, ua, disposition, mime, length) -> {
            report("auth-download " + url + " " + mime + " " + length + " " + disposition);
            if (mDownloaded) return;
            mDownloaded = true;
            // Later, so an error the navigation would report comes first.
            mWeb.postDelayed(() -> mWeb.loadUrl(mHttp + "/basic"), 2000);
        });
        mWeb.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                report("auth-finished " + url);
                // Each step once: a page that stays (after a download or a
                // canceled certificate error) finishes again.
                if (url.equals(mHttp + "/start") && mStep == 0) {
                    mStep = 1;
                    view.loadUrl(mHttp + "/report.bin");
                } else if (url.equals(mHttp + "/basic") && mStep == 1) {
                    mStep = 2;
                    // The page shown (the server's 401 page), then the app
                    // stores the credentials and loads the page again.
                    view.evaluateJavascript("document.title", t -> {
                        report("auth-page " + t);
                        WebViewDatabase.getInstance(AuthActivity.this)
                                .setHttpAuthUsernamePassword("127.0.0.1", AuthServers.REALM,
                                        AuthServers.USER, AuthServers.PASSWORD);
                        report("auth-stored " + WebViewDatabase.getInstance(AuthActivity.this)
                                .hasHttpAuthUsernamePassword());
                        view.loadUrl(mHttp + "/basic?again=1");
                    });
                } else if (url.equals(mHttp + "/basic?again=1") && mStep == 2) {
                    mStep = 3;
                    view.evaluateJavascript("document.title", t -> {
                        report("auth-page " + t);
                        view.loadUrl(mTls + "/tls");
                    });
                } else if (url.equals(mTls + "/tls?again=1") && mStep == 3) {
                    mStep = 4;
                    view.evaluateJavascript("document.title", t -> {
                        report("auth-page " + t);
                        report("auth-done");
                    });
                }
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request,
                    WebResourceError error) {
                report("auth-error " + error.getErrorCode() + " " + request.getUrl());
            }

            @Override
            public void onReceivedHttpError(WebView view, WebResourceRequest request,
                    WebResourceResponse response) {
                report("auth-http-error " + response.getStatusCode() + " " + request.getUrl());
            }

            @Override
            @SuppressWarnings("deprecation")
            public void onReceivedHttpAuthRequest(WebView view, HttpAuthHandler handler,
                    String host, String realm) {
                mAuthAsked++;
                report("auth-request " + host + " " + realm + " use-stored="
                        + handler.useHttpAuthUsernamePassword());
                if (mAuthAsked == 1) {
                    handler.cancel();
                    return;
                }
                // The deprecated WebView method reads WebViewDatabase too.
                String[] stored = view.getHttpAuthUsernamePassword(host, realm);
                report("auth-proceed " + (stored == null ? "none" : stored[0]));
                if (stored == null) {
                    handler.cancel();
                } else {
                    handler.proceed(stored[0], stored[1]);
                }
            }

            @Override
            public void onReceivedSslError(WebView view, SslErrorHandler handler,
                    SslError error) {
                mSslAsked++;
                report("ssl-error " + error.getPrimaryError() + " " + error.getUrl()
                        + " issued-to=" + error.getCertificate().getIssuedTo().getCName());
                if (mSslAsked == 1) {
                    handler.cancel();
                    view.postDelayed(() -> view.loadUrl(mTls + "/tls?again=1"), 2000);
                } else {
                    handler.proceed();
                }
            }

            @Override
            public void onReceivedClientCertRequest(WebView view, ClientCertRequest request) {
                StringBuilder p = new StringBuilder();
                Principal[] principals = request.getPrincipals();
                for (int i = 0; principals != null && i < principals.length; i++) {
                    if (i > 0) p.append(';');
                    p.append(principals[i].getName());
                }
                report("client-cert " + request.getHost() + " " + request.getPort() + " " + p);
                request.cancel();
            }
        });
        new Thread(() -> {
            try {
                int http = AuthServers.http();
                int tls = AuthServers.tls();
                runOnUiThread(() -> {
                    mHttp = "http://127.0.0.1:" + http;
                    mTls = "https://127.0.0.1:" + tls;
                    report("auth-servers " + http + " " + tls);
                    mWeb.loadUrl(mHttp + "/start");
                });
            } catch (Exception e) {
                report("auth-servers failed " + e);
            }
        }, "auth-servers").start();
    }

    @Override
    protected void onDestroy() {
        if (mWeb != null) mWeb.destroy();
        super.onDestroy();
    }
}
