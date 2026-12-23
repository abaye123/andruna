package org.andruna.webview;

import android.app.Activity;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.net.Uri;
import android.os.Bundle;
import android.os.Message;
import android.util.Log;
import android.view.Gravity;
import android.webkit.ConsoleMessage;
import android.webkit.CookieManager;
import android.webkit.GeolocationPermissions;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.ServiceWorkerClient;
import android.webkit.ServiceWorkerController;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * A header and a WebView below it. The WebView loads a page from the
 * APK's assets that calls a JavaScript interface, logs to the console and
 * styles itself from an asset; then the activity walks through
 * evaluateJavascript, a link the page follows (shouldOverrideUrlLoading),
 * back, loadDataWithBaseURL and cookies. Every callback is reported at
 * warning level ("webview: ..."), which sysd logs; the WebView test
 * (crates/andruna-sysd/tests/webview_activity.rs) reads the reports.
 */
public class MainActivity extends Activity {
    /** The header's color; the page's background is in style.css. */
    static final int HEADER = 0xFF00897B;

    private WebView mWeb;
    private WebView mChild;
    private static volatile MainActivity sSelf;

    /** The pages the app serves through shouldInterceptRequest, and a page
     *  it does not (it loads from the network). */
    static final String LOCAL = "https://localhost/";
    static final String ASSETS = "https://appassets.androidplatform.net/assets/web/assets.html";
    static final String EXTERNAL = "https://example.com/";
    /** The bench's runs, in turn: assets with requests offered to the app
     *  (which passes them), assets without, the app's local server. */
    private static final String[] BENCH = {"file-on", "file-off", "local"};
    private static final int BENCH_RUNS = 9;
    private WebViewClient mClient;
    private final WebViewClient mPlain = new WebViewClient();
    private int mBench;
    private boolean mInterceptDone;
    private volatile boolean mStringOffered;
    private LinearLayout mRoot;
    private int mFinished;
    /** Set when the back key went back from the data page. */
    private boolean mBackKey;

    static void report(String s) {
        Log.w("WebViewTest", "webview: " + s);
    }

    static void reportPackage(String what, PackageInfo p) {
        report(what + (p == null ? "null"
                : p.packageName + " " + p.versionName + " " + p.getLongVersionCode()));
    }

    /**
     * The check hybrid app frameworks make before they create their
     * WebView: the first number of the provider's versionName is the
     * Chromium major version, at least {@code min}.
     */
    static String minimumWebView(PackageInfo p, int min) {
        Matcher m = Pattern.compile("(\\d+)").matcher(p.versionName);
        if (!m.find()) return "no-version";
        int major = Integer.parseInt(m.group(0));
        return (major >= min ? "ok" : "too-old") + " major=" + major;
    }

    /** androidx.webkit's view of the provider (its boundary interfaces). */
    public interface ProviderFactory {
        String[] getSupportedFeatures();

        java.lang.reflect.InvocationHandler getWebkitToCompatConverter();
    }

    public interface Converter {
        java.lang.reflect.InvocationHandler convertSettings(android.webkit.WebSettings s);
    }

    public interface SettingsGlue {
        void setAlgorithmicDarkeningAllowed(boolean allow);

        boolean isAlgorithmicDarkeningAllowed();
    }

    @SuppressWarnings("unchecked")
    static <T> T boundary(Class<T> c, java.lang.reflect.InvocationHandler h) {
        return (T) java.lang.reflect.Proxy.newProxyInstance(MainActivity.class.getClassLoader(),
                new Class<?>[] {c}, h);
    }

    /**
     * What androidx.webkit does: the provider's factory by class name from
     * the WebView class loader, its features, and
     * WebSettingsCompat.setAlgorithmicDarkeningAllowed through it.
     */
    static String androidxGlue(android.webkit.WebSettings settings) {
        try {
            Class<?> c = Class.forName("org.chromium.support_lib_glue.SupportLibReflectionUtil",
                    false, WebView.getWebViewClassLoader());
            ProviderFactory f = boundary(ProviderFactory.class,
                    (java.lang.reflect.InvocationHandler) c
                            .getDeclaredMethod("createWebViewProviderFactory").invoke(null));
            String features = String.join(",", f.getSupportedFeatures());
            SettingsGlue g = boundary(SettingsGlue.class,
                    boundary(Converter.class, f.getWebkitToCompatConverter())
                            .convertSettings(settings));
            boolean before = g.isAlgorithmicDarkeningAllowed();
            g.setAlgorithmicDarkeningAllowed(true);
            return "features=" + features + " darkening=" + before + "," + g.isAlgorithmicDarkeningAllowed()
                    + "," + settings.isAlgorithmicDarkeningAllowed();
        } catch (ReflectiveOperationException | RuntimeException e) {
            return "failed " + e;
        }
    }

    /** The page's interface object ("Android"). */
    public static final class Bridge {
        @JavascriptInterface
        public String greet(String who, int times) {
            report("js-call greet " + who + " " + times + " on " + Thread.currentThread().getName());
            return "Hello " + who + " x" + times;
        }

        @JavascriptInterface
        public void done(String what) {
            report("js-done " + what);
            MainActivity a = sSelf;
            if (a != null) a.runOnUiThread(() -> a.onDone(what));
        }

        /** Not annotated: invisible to the page. */
        public String hidden() {
            return "hidden";
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        sSelf = this;
        LinearLayout root = new LinearLayout(this);
        mRoot = root;
        root.setOrientation(LinearLayout.VERTICAL);
        root.setFitsSystemWindows(true);
        TextView header = new TextView(this);
        header.setText("WebView test");
        header.setTextColor(Color.WHITE);
        header.setTextSize(20);
        header.setGravity(Gravity.CENTER);
        header.setBackgroundColor(HEADER);
        int h = (int) (64 * getResources().getDisplayMetrics().density);
        root.addView(header, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, h));
        // The provider package before any WebView is loaded (the update
        // service's answer), as hybrid app frameworks check it.
        reportPackage("package-before ", WebView.getCurrentWebViewPackage());
        mWeb = new WebView(this);
        // ... and the package WebViewFactory loaded.
        PackageInfo loaded = WebView.getCurrentWebViewPackage();
        reportPackage("package ", loaded);
        if (loaded != null) {
            try {
                PackageInfo pm = getPackageManager().getPackageInfo(loaded.packageName, 0);
                ApplicationInfo ai = pm.applicationInfo;
                report("pm-package " + pm.packageName + " " + pm.versionName
                        + " system=" + ((ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0)
                        + " installed=" + ((ai.flags & ApplicationInfo.FLAG_INSTALLED) != 0)
                        + " enabled=" + ai.enabled);
            } catch (PackageManager.NameNotFoundException e) {
                report("pm-package missing " + e.getMessage());
            }
            report("minimum-webview " + minimumWebView(loaded, 60));
        }
        root.addView(mWeb, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        setContentView(root);

        mWeb.getSettings().setJavaScriptEnabled(true);
        mWeb.getSettings().setDomStorageEnabled(true);
        mWeb.getSettings().setSupportMultipleWindows(true);
        mWeb.getSettings().setJavaScriptCanOpenWindowsAutomatically(true);
        mWeb.setDownloadListener((url, ua, disposition, mime, length) ->
                report("download " + url + " " + mime));
        mWeb.addJavascriptInterface(new Bridge(), "Android");
        report("user-agent " + mWeb.getSettings().getUserAgentString());
        report("androidx " + androidxGlue(mWeb.getSettings()));
        mWeb.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage m) {
                report("console " + m.messageLevel() + " " + m.message() + " @" + m.lineNumber());
                return true;
            }

            @Override
            public void onReceivedTitle(WebView view, String title) {
                report("title " + title);
            }

            /** The page's location request: allowed for this document. */
            @Override
            public void onGeolocationPermissionsShowPrompt(String origin,
                    GeolocationPermissions.Callback callback) {
                report("geo-prompt " + origin);
                callback.invoke(origin, true, false);
            }

            @Override
            public boolean onShowFileChooser(WebView view, ValueCallback<Uri[]> callback,
                    FileChooserParams params) {
                report("chooser " + String.join(",", params.getAcceptTypes()) + " mode "
                        + params.getMode());
                File f = new File(getFilesDir(), "pick.txt");
                try (FileOutputStream out = new FileOutputStream(f)) {
                    out.write("picked text".getBytes(StandardCharsets.UTF_8));
                } catch (IOException e) {
                    report("chooser write failed " + e);
                }
                callback.onReceiveValue(new Uri[] {Uri.fromFile(f)});
                return true;
            }

            @Override
            public boolean onCreateWindow(WebView view, boolean dialog, boolean gesture,
                    Message result) {
                report("create-window gesture=" + gesture);
                mChild = new WebView(MainActivity.this);
                mChild.getSettings().setJavaScriptEnabled(true);
                mChild.setWebViewClient(new WebViewClient() {
                    @Override
                    public void onPageFinished(WebView v, String url) {
                        report("child finished " + url + " title=" + v.getTitle());
                        mWeb.evaluateJavascript("window.popup.close(); 1", null);
                    }
                });
                mChild.setWebChromeClient(new WebChromeClient() {
                    @Override
                    public void onCloseWindow(WebView window) {
                        report("close-window " + (window == mChild));
                        mRoot.removeView(mChild);
                        mChild.destroy();
                        mChild = null;
                        showDialog();
                    }
                });
                mRoot.addView(mChild, new LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT, 200));
                ((WebView.WebViewTransport) result.obj).setWebView(mChild);
                result.sendToTarget();
                return true;
            }
        });
        // Requests of the page's workers: the app's local server answers
        // https://localhost/ (as hybrid app frameworks set it up).
        ServiceWorkerController.getInstance().setServiceWorkerClient(new ServiceWorkerClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebResourceRequest request) {
                report("sw-intercept " + request.getUrl() + " ui=" + onUiThread());
                return LocalServer.serve(MainActivity.this, request);
            }
        });
        mClient = new WebViewClient() {
            /** Every request of the page: the app's origins are served by
             *  its local server, the rest go to the deprecated overload
             *  (WebViewClient's default) and load from the network. */
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view,
                    WebResourceRequest request) {
                if (LocalServer.handles(request.getUrl())) {
                    String path = String.valueOf(request.getUrl().getPath());
                    if (!path.startsWith("/r.") && !path.startsWith("/bench")) {
                        report("intercept " + request.getMethod() + " " + request.getUrl()
                                + " main-frame=" + request.isForMainFrame()
                                + " ui=" + onUiThread());
                    }
                    return LocalServer.serve(MainActivity.this, request);
                }
                return super.shouldInterceptRequest(view, request);
            }

            @Override
            @SuppressWarnings("deprecation")
            public WebResourceResponse shouldInterceptRequest(WebView view, String url) {
                if (!mStringOffered && url.equals("file:///android_asset/index.html")) {
                    mStringOffered = true;
                    report("intercept-string " + url + " ui=" + onUiThread());
                }
                return null;
            }

            @Override
            public void onLoadResource(WebView view, String url) {
                if (url.equals("https://localhost/style.css")) {
                    report("load-resource " + url + " ui=" + onUiThread());
                }
            }

            @Override
            public void onPageStarted(WebView view, String url, android.graphics.Bitmap icon) {
                report("started " + url);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                report("finished " + url + " title=" + view.getTitle());
                next(url);
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                report("override " + request.getUrl());
                return false;
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request,
                    WebResourceError error) {
                report("error " + error.getErrorCode() + " " + request.getUrl());
                if (request.getUrl().toString().equals(EXTERNAL)) interceptDone();
            }
        };
        mWeb.setWebViewClient(mClient);
        mWeb.loadUrl("file:///android_asset/index.html");
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::back);
        }
    }

    /** copyBackForwardList as "size index current-url". */
    private String history() {
        android.webkit.WebBackForwardList l = mWeb.copyBackForwardList();
        android.webkit.WebHistoryItem c = l.getCurrentItem();
        return l.getSize() + " " + l.getCurrentIndex() + " " + (c == null ? "-" : c.getUrl());
    }

    private void next(String url) {
        mFinished++;
        if (url.equals(EXTERNAL)) {
            interceptDone();
            return;
        }
        if (url.equals(LOCAL + "?again=1")) {
            report("intercept-done");
            return;
        }
        if (url.equals("file:///android_asset/index.html") && mFinished == 1) {
            mWeb.evaluateJavascript(
                    "document.getElementById('greeting').textContent + '|' + "
                            + "getComputedStyle(document.body).backgroundColor + '|' + "
                            + "typeof Android.hidden",
                    v -> {
                        report("eval " + v);
                        // A link the page follows.
                        mWeb.evaluateJavascript("document.getElementById('next').click()", null);
                    });
        } else if (url.equals("file:///android_asset/second.html")) {
            report("can-go-back " + mWeb.canGoBack());
            report("history " + history());
            mWeb.goBack();
        } else if (url.equals("file:///android_asset/index.html") && mBackKey) {
            mBackKey = false;
            report("back-key-done");
            mWeb.loadUrl("file:///android_asset/features.html");
            // The page asks for the location while this thread is busy: the
            // request is the new document's, and still gets its prompt.
            android.os.SystemClock.sleep(1500);
        } else if (url.equals("file:///android_asset/features.html")) {
            // A file input, a download link, a popup.
            mWeb.evaluateJavascript("document.getElementById('file').click(); 1", v ->
                    mWeb.evaluateJavascript("document.getElementById('dl').click(); 1", w ->
                            mWeb.evaluateJavascript("window.popup = window.open('popup.html'); 1",
                                    null)));
        } else if (url.equals("file:///android_asset/index.html")) {
            report("back-done");
            report("history " + history());
            mWeb.loadDataWithBaseURL("file:///android_asset/",
                    "<html><head><title>Data page</title><link rel=stylesheet href=style.css>"
                            + "</head><body><p id=greeting>data</p>"
                            + "<input id=field oninput=\"Android.done('typed ' + this.value); "
                            + "var p = document.getElementById('mirror'); "
                            + "p.textContent = this.value.replace(/[A-Za-z]/g, ''); "
                            + "if (p.textContent) Android.done('rtl ' + p.matches(':dir(rtl)') + ' ' "
                            + "+ getComputedStyle(p).direction)\">"
                            + "<p id=mirror dir=auto></p>"
                            + "</body></html>",
                    "text/html", "utf-8", null);
        } else if (url.equals("file:///android_asset/")) {
            CookieManager cm = CookieManager.getInstance();
            cm.setCookie("https://example.invalid/", "flavor=mint", ok -> {
                report("cookie-set " + ok);
                report("cookie " + cm.getCookie("https://example.invalid/page"));
                report("all-done");
                // Keys typed into the page go to its focused field.
                mWeb.evaluateJavascript("var f = document.getElementById('field'); f.focus(); "
                        + "var r = f.getBoundingClientRect(); "
                        + "document.activeElement.id + ' ' + Math.round((r.left + r.width / 2) "
                        + "* devicePixelRatio) + ' ' + Math.round((r.top + r.height / 2) "
                        + "* devicePixelRatio)", v -> {
                            report("focused " + v);
                            // Android's focus too: keys of the task window reach the page.
                            report("android-focus " + mWeb.requestFocus());
                        });
            });
        }
    }

    static boolean onUiThread() {
        return android.os.Looper.myLooper() == android.os.Looper.getMainLooper();
    }

    /** A page's report (main thread): the next step of the intercept flow. */
    private void onDone(String what) {
        if (mInterceptDone) return;
        if (what.startsWith("local ")) {
            mWeb.loadUrl(ASSETS);
        } else if (what.startsWith("appassets ") || what.startsWith("bench ")) {
            benchNext();
        }
    }

    /** The bench page (50 subresources) in turn with and without offered
     *  requests and from the local server; then a page the app does not
     *  serve. */
    private void benchNext() {
        if (mBench == BENCH_RUNS) {
            mWeb.setWebViewClient(mClient);
            mWeb.loadUrl(EXTERNAL);
            return;
        }
        String mode = BENCH[mBench % BENCH.length];
        mBench++;
        mWeb.setWebViewClient(mode.equals("file-off") ? mPlain : mClient);
        String page = mode.equals("local") ? LOCAL + "bench.html"
                : "file:///android_asset/web/bench.html";
        mWeb.loadUrl(page + "?mode=" + mode + "&run=" + mBench);
    }

    /** The external page finished (or failed offline): back to the local
     *  page, whose color the window checks then. */
    private void interceptDone() {
        if (mInterceptDone) return;
        mInterceptDone = true;
        mWeb.loadUrl(LOCAL + "?again=1");
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        report("window-focus " + (focus ? 1 : 0));
    }

    /** A dialog over the WebView: its surface is drawn above the main
     *  window's, so the WebView's window is cut where the dialog is. */
    private void showDialog() {
        android.app.AlertDialog d = new android.app.AlertDialog.Builder(this)
                .setTitle("Over the WebView")
                .setMessage("A dialog drawn above the page.")
                .create();
        d.setOnShowListener(x -> report("dialog shown"));
        d.setOnDismissListener(x -> {
            report("dialog dismissed");
            // The app's own origin, served through shouldInterceptRequest.
            // Later, so the test sees the first page again after the dialog
            // before the interception pages replace it.
            mWeb.postDelayed(() -> mWeb.loadUrl(LOCAL), 3000);
        });
        d.show();
    }

    /** The back key: back in the WebView's history (as browsers do). */
    private void back() {
        report("back-key " + mWeb.canGoBack());
        if (mWeb.canGoBack()) {
            mBackKey = true;
            mWeb.goBack();
        } else {
            finish();
        }
    }

    @Override
    public void onBackPressed() {
        back();
    }

    @Override
    protected void onDestroy() {
        if (mWeb != null) mWeb.destroy();
        super.onDestroy();
    }
}
