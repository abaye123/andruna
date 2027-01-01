/*
 * One android.webkit.WebView on a WebView2 view of the host (ADR 0116).
 */
package org.andruna.webkit;

import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Picture;
import android.graphics.Rect;
import android.graphics.drawable.Drawable;
import android.net.Uri;
import android.net.http.SslCertificate;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Message;
import android.os.SystemClock;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.util.Log;
import android.view.DragEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.webkit.ConsoleMessage;
import android.webkit.DownloadListener;
import android.webkit.JavascriptInterface;
import android.webkit.MimeTypeMap;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.ValueCallback;
import android.webkit.WebBackForwardList;
import android.webkit.WebChromeClient;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.webkit.WebViewProvider;
import android.webkit.WebViewRenderProcess;
import android.webkit.WebViewRenderProcessClient;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.BufferedWriter;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executor;

/**
 * The view's window is a WebView2 view in a host window that sysd's
 * compositor made a child of the task window; this class keeps it at the
 * View's place (location in its window, size, visible part) and turns the
 * host's events into WebViewClient and WebChromeClient calls. Input,
 * focus, IME, scrolling and drawing happen in WebView2: the View itself
 * draws nothing and sees no input.
 */
final class WebViewImpl implements WebViewProvider, WebViewProvider.ViewDelegate,
        WebViewProvider.ScrollDelegate {
    private static final String TAG = HostBridge.TAG;

    private final Provider mProvider;
    private final WebView mWebView;
    private final WebView.PrivateAccess mPrivate;
    private final Context mContext;
    private final int mId;
    private final Settings mSettings;
    private final Geolocation mGeolocation;
    private final History mHistory = new History();
    private final Map<String, Object> mInterfaces = new ConcurrentHashMap<>();
    private final boolean mRequireAnnotation;

    private volatile WebViewClient mClient = new WebViewClient();
    private WebChromeClient mChrome;
    private DownloadListener mDownloads;
    private WebViewRenderProcessClient mRenderClient;
    private Executor mRenderExecutor;
    /** A page whose process is gone again this soon is not loaded once more. */
    private static final long RELOAD_AGAIN_MS = 60_000;
    /** When the page was loaded again after its process was gone, or 0. */
    private long mReloadedAt;
    private boolean mAskOverride;
    /** The page's camera and microphone requests the app has not answered. */
    private final List<MediaPermission> mPermissions = new ArrayList<>();
    /** Every request is offered to this side (see updateIntercept). */
    private volatile boolean mIntercept;
    private volatile boolean mClientIntercepts;
    private volatile boolean mLoadResource;

    private volatile String mUrl;
    private volatile String mOriginalUrl;
    private volatile String mTitle;
    private volatile boolean mCanGoBack;
    private volatile boolean mCanGoForward;
    private volatile int mProgress = 100;
    private boolean mPaused;
    private boolean mDestroyed;
    private boolean mWindowVisible = true;
    /** setBackgroundColor's color (ARGB), or null: WebView2's white. */
    private Integer mBackground;

    private final int[] mLocation = new int[2];
    private final int[] mScratch = new int[2];
    private final Rect mVisible = new Rect();
    private String mLastBounds = "";

    private final ViewTreeObserver.OnPreDrawListener mPreDraw = () -> {
        updateBounds();
        return true;
    };
    private final ViewTreeObserver.OnScrollChangedListener mScrolled = this::updateBounds;
    private final ViewTreeObserver.OnGlobalLayoutListener mLayout = this::updateBounds;

    WebViewImpl(Provider provider, WebView webView, WebView.PrivateAccess privateAccess) {
        mProvider = provider;
        mWebView = webView;
        mPrivate = privateAccess;
        mContext = webView.getContext();
        mId = HostBridge.newViewId();
        mSettings = new Settings(mContext, this::settingsChanged);
        mGeolocation = new Geolocation(mContext, mSettings, () -> mChrome,
                provider.geolocation());
        int target = mContext.getApplicationInfo() == null ? Build.VERSION_CODES.CUR_DEVELOPMENT
                : mContext.getApplicationInfo().targetSdkVersion;
        mRequireAnnotation = target >= Build.VERSION_CODES.JELLY_BEAN_MR1;
    }

    // --- commands -------------------------------------------------------------------

    private JSONObject command(String op) {
        JSONObject c = HostBridge.op(op);
        put(c, "id", mId);
        return c;
    }

    private static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }

    private void send(JSONObject c) {
        send(c, null);
    }

    private void send(JSONObject c, byte[] data) {
        if (mDestroyed) return;
        HostBridge.send(c, data);
    }

    private JSONObject settingsJson() {
        JSONObject s = new JSONObject();
        put(s, "javascript", mSettings.getJavaScriptEnabled());
        put(s, "userAgent", mSettings.getUserAgentString());
        put(s, "scale", (double) mContext.getResources().getDisplayMetrics().density);
        put(s, "zoom", mSettings.zoomEnabled());
        put(s, "debugging", Provider.sDebugging);
        put(s, "multipleWindows", mSettings.supportMultipleWindows());
        put(s, "universalAccess", mSettings.getAllowUniversalAccessFromFileURLs());
        int dark = mSettings.darkening(mContext);
        put(s, "darkScheme", (dark & Settings.DARK_SCHEME) != 0);
        put(s, "autoDark", (dark & Settings.AUTO_DARK) != 0);
        if (mBackground != null) {
            put(s, "background", (long) mBackground & 0xFFFFFFFFL);
        }
        return s;
    }

    void settingsChanged() {
        JSONObject c = command("settings");
        put(c, "settings", settingsJson());
        send(c);
    }

    private JSONObject boundsJson(int x, int y, int w, int h, boolean visible, Rect clip) {
        return boundsJson(x, y, w, h, visible, clip, null);
    }

    private JSONObject boundsJson(int x, int y, int w, int h, boolean visible, Rect clip,
            List<Rect> holes) {
        JSONObject b = new JSONObject();
        put(b, "x", x);
        put(b, "y", y);
        put(b, "width", w);
        put(b, "height", h);
        put(b, "visible", visible);
        put(b, "main", inMainWindow());
        int surface = surfaceId();
        put(b, "window", taskWindow(surface));
        put(b, "surface", surface & ((1 << SURFACE_BITS) - 1));
        if (clip != null) {
            JSONArray a = new JSONArray();
            a.put(clip.left).put(clip.top).put(clip.right).put(clip.bottom);
            put(b, "clip", a);
        }
        if (holes != null && !holes.isEmpty()) {
            JSONArray a = new JSONArray();
            for (Rect r : holes) {
                a.put(new JSONArray().put(r.left).put(r.top).put(r.right).put(r.bottom));
            }
            put(b, "holes", a);
        }
        return b;
    }

    /** Whether the view is in its activity's main window (not a dialog or
     *  popup window): the task's surfaces above that window's cut it. */
    private boolean inMainWindow() {
        ViewGroup.LayoutParams lp = mWebView.getRootView().getLayoutParams();
        return !(lp instanceof android.view.WindowManager.LayoutParams)
                || ((android.view.WindowManager.LayoutParams) lp).type
                        == android.view.WindowManager.LayoutParams.TYPE_BASE_APPLICATION;
    }

    /** The bits of a surface's id that are the task window's own (ADR 0270). */
    private static final int SURFACE_BITS = 20;

    /**
     * The number of the app's task window that shows the view, which the id
     * of its window's surface carries; 0 while it has no surface.
     */
    private static int taskWindow(int surface) {
        return surface > 0 ? (surface >> SURFACE_BITS) + 1 : 0;
    }

    /** The id of the surface of the view's window; 0 while it has none. */
    private int surfaceId() {
        android.view.ViewRootImpl root = mWebView.getViewRootImpl();
        if (root == null) return 0;
        android.view.SurfaceControl surface = root.getSurfaceControl();
        if (surface == null || !surface.isValid()) return 0;
        return Math.max(0, surface.getLayerId());
    }

    /**
     * The activity window's root view, whose window is the task window's
     * main surface, or null when the view's context has no activity.
     */
    private View mainWindowRoot() {
        Context c = mContext;
        while (c instanceof android.content.ContextWrapper) {
            if (c instanceof android.app.Activity) {
                android.view.Window w = ((android.app.Activity) c).getWindow();
                return w != null ? w.peekDecorView() : null;
            }
            c = ((android.content.ContextWrapper) c).getBaseContext();
        }
        return null;
    }

    /** Where a view's window is on the display (its frame's corner). */
    private void windowOrigin(View root, int[] out) {
        root.getLocationOnScreen(out);
        root.getLocationInWindow(mScratch);
        out[0] -= mScratch[0];
        out[1] -= mScratch[1];
    }

    /**
     * The view's place in the task window, where its host window goes: in
     * the activity's window its location there; in another window (a
     * dialog, a popup) its location in that window moved by that window's
     * offset from the activity's window, as the compositor places the
     * dialog's surface (ADR 0108). A view in a window whose activity is
     * unknown keeps its location in its window.
     */
    private void locationInTask(int[] out) {
        mWebView.getLocationInWindow(out);
        if (inMainWindow()) {
            return;
        }
        View main = mainWindowRoot();
        View root = mWebView.getRootView();
        if (main == null || main == root || !main.isAttachedToWindow()) {
            return;
        }
        int[] own = new int[2];
        int[] task = new int[2];
        windowOrigin(root, own);
        windowOrigin(main, task);
        out[0] += own[0] - task[0];
        out[1] += own[1] - task[1];
    }

    /** At most this many views drawn over the WebView are cut out. */
    private static final int MAX_HOLES = 8;

    /**
     * The parts of the view that other views of its window draw over: the
     * siblings after it and after each of its ancestors (drawn later, so
     * above it), visible and overlapping it, relative to the view's frame.
     * The host window shows the page everywhere else; a close button or an
     * image on top of the WebView stays visible.
     */
    private List<Rect> coveringViews(int w, int h) {
        List<Rect> holes = new java.util.ArrayList<>();
        int[] own = new int[2];
        mWebView.getLocationInWindow(own);
        Rect self = new Rect(0, 0, w, h);
        View child = mWebView;
        android.view.ViewParent p = child.getParent();
        while (p instanceof ViewGroup && holes.size() < MAX_HOLES) {
            ViewGroup g = (ViewGroup) p;
            int i = g.indexOfChild(child);
            for (int j = i + 1; j < g.getChildCount() && holes.size() < MAX_HOLES; j++) {
                addCovering(g.getChildAt(j), own, self, holes, 0);
            }
            child = g;
            p = g.getParent();
        }
        return holes;
    }

    /**
     * Adds {@code v}'s part over the WebView when it draws something
     * opaque itself (a background, an image, text); a container without a
     * visible background (none, or a transparent color, as a layout laid
     * over the page) is looked into instead, and a view that draws nothing
     * (no visible background, no image, no text) is passed over, so
     * neither hides the page.
     */
    private void addCovering(View v, int[] own, Rect self, List<Rect> holes, int depth) {
        if (holes.size() >= MAX_HOLES || v.getVisibility() != View.VISIBLE
                || v.getWidth() <= 0 || v.getHeight() <= 0 || v.getAlpha() <= 0f) {
            return;
        }
        int[] at = new int[2];
        v.getLocationInWindow(at);
        Rect r = new Rect(at[0] - own[0], at[1] - own[1],
                at[0] - own[0] + v.getWidth(), at[1] - own[1] + v.getHeight());
        if (!Rect.intersects(r, self)) {
            return;
        }
        boolean background = drawsBackground(v);
        // A container's own drawing without a background (scroll edges,
        // decorations) is not taken for cover: its children are.
        if (v instanceof ViewGroup && !background) {
            if (depth < 4) {
                ViewGroup g = (ViewGroup) v;
                for (int k = 0; k < g.getChildCount(); k++) {
                    addCovering(g.getChildAt(k), own, self, holes, depth + 1);
                }
            }
            return;
        }
        if (!background && drawsNothing(v)) {
            return;
        }
        r.intersect(self);
        holes.add(r);
    }

    /** Whether {@code v} has a background that shows (not none, not fully transparent). */
    static boolean drawsBackground(View v) {
        Drawable bg = v.getBackground();
        if (bg == null || !bg.isVisible() || bg.getAlpha() == 0) {
            return false;
        }
        if (bg instanceof android.graphics.drawable.ColorDrawable) {
            return ((android.graphics.drawable.ColorDrawable) bg).getAlpha() != 0;
        }
        return bg.getOpacity() != android.graphics.PixelFormat.TRANSPARENT;
    }

    /**
     * Whether {@code v}, which has no visible background, draws nothing of
     * its own: it does not draw at all, or it is an image without an image
     * or a text view without text or drawables.
     */
    static boolean drawsNothing(View v) {
        if (v.getForeground() != null) {
            return false;
        }
        // A plain View draws only its background (a touch catcher laid
        // over the page).
        if (v.willNotDraw() || v.getClass() == View.class) {
            return true;
        }
        if (v instanceof android.widget.ImageView) {
            return ((android.widget.ImageView) v).getDrawable() == null;
        }
        if (v instanceof android.widget.TextView) {
            android.widget.TextView t = (android.widget.TextView) v;
            for (Drawable d : t.getCompoundDrawables()) {
                if (d != null) return false;
            }
            CharSequence text = t.getText();
            CharSequence hint = t.getHint();
            return (text == null || text.length() == 0)
                    && (hint == null || hint.length() == 0);
        }
        return false;
    }

    /** Sends the view's frame when it changed. */
    void updateBounds() {
        if (mDestroyed) return;
        int w = mWebView.getWidth();
        int h = mWebView.getHeight();
        boolean visible = mWebView.isAttachedToWindow() && mWebView.isShown() && mWindowVisible
                && w > 0 && h > 0;
        Rect clip = null;
        List<Rect> holes = null;
        if (visible) {
            locationInTask(mLocation);
            if (!mWebView.getLocalVisibleRect(mVisible)) {
                visible = false;
            } else if (mVisible.left != 0 || mVisible.top != 0 || mVisible.right != w
                    || mVisible.bottom != h) {
                clip = new Rect(mVisible);
            }
            holes = coveringViews(w, h);
        }
        String key = mLocation[0] + "," + mLocation[1] + "," + w + "," + h + "," + visible + ","
                + clip + "," + holes + "," + (visible ? surfaceId() : 0);
        if (key.equals(mLastBounds)) return;
        mLastBounds = key;
        JSONObject c = command("bounds");
        put(c, "bounds", boundsJson(mLocation[0], mLocation[1], w, h, visible, clip, holes));
        send(c);
    }

    // --- WebViewProvider --------------------------------------------------------------

    @Override
    public void init(Map<String, Object> javaScriptInterfaces, boolean privateBrowsing) {
        HostBridge.register(mId, this);
        // Keys reach a focused WebView through Android's input path too.
        mWebView.setFocusable(true);
        mWebView.setFocusableInTouchMode(true);
        JSONObject c = command("create");
        put(c, "bounds", boundsJson(0, 0, 0, 0, false, null));
        put(c, "settings", settingsJson());
        put(c, "language", java.util.Locale.getDefault().toLanguageTag());
        send(c);
        // A service worker client may intercept before any WebViewClient.
        updateIntercept();
        if (javaScriptInterfaces != null) {
            for (Map.Entry<String, Object> e : javaScriptInterfaces.entrySet()) {
                addJavascriptInterface(e.getValue(), e.getKey());
            }
        }
    }

    @Override
    public void setHorizontalScrollbarOverlay(boolean overlay) {}

    @Override
    public void setVerticalScrollbarOverlay(boolean overlay) {}

    @Override
    public boolean overlayHorizontalScrollbar() {
        return true;
    }

    @Override
    public boolean overlayVerticalScrollbar() {
        return true;
    }

    @Override
    public int getVisibleTitleHeight() {
        return 0;
    }

    @Override
    public SslCertificate getCertificate() {
        return null;
    }

    @Override
    public void setCertificate(SslCertificate certificate) {}

    @Override
    public void savePassword(String host, String username, String password) {}

    @Override
    public void setHttpAuthUsernamePassword(String host, String realm, String username,
            String password) {
        mProvider.getWebViewDatabase(mContext).setHttpAuthUsernamePassword(host, realm,
                username, password);
    }

    @Override
    public String[] getHttpAuthUsernamePassword(String host, String realm) {
        return mProvider.getWebViewDatabase(mContext).getHttpAuthUsernamePassword(host, realm);
    }

    @Override
    public void destroy() {
        if (mDestroyed) return;
        send(command("destroy"));
        mDestroyed = true;
        mGeolocation.destroyed();
        MessagePorts.viewDestroyed(mId);
        for (MediaPermission p : mPermissions) p.cancel();
        mPermissions.clear();
        HostBridge.unregister(mId);
    }

    @Override
    public void setNetworkAvailable(boolean networkUp) {}

    @Override
    public WebBackForwardList saveState(Bundle outState) {
        return null;
    }

    @Override
    public boolean savePicture(Bundle b, File dest) {
        return false;
    }

    @Override
    public boolean restorePicture(Bundle b, File src) {
        return false;
    }

    @Override
    public WebBackForwardList restoreState(Bundle inState) {
        return null;
    }

    @Override
    public void loadUrl(String url, Map<String, String> additionalHttpHeaders) {
        if (url == null) return;
        if (url.startsWith("javascript:")) {
            String script = url.substring("javascript:".length());
            try {
                script = Uri.decode(script);
            } catch (RuntimeException e) {
                // as given
            }
            evaluateJavaScript(script, null);
            return;
        }
        mUrl = url;
        mOriginalUrl = url;
        JSONObject c = command("load");
        put(c, "url", url);
        if (additionalHttpHeaders != null && !additionalHttpHeaders.isEmpty()) {
            JSONArray h = new JSONArray();
            for (Map.Entry<String, String> e : additionalHttpHeaders.entrySet()) {
                h.put(new JSONArray().put(e.getKey()).put(e.getValue()));
            }
            put(c, "headers", h);
        }
        send(c);
    }

    @Override
    public void loadUrl(String url) {
        loadUrl(url, null);
    }

    @Override
    public void postUrl(String url, byte[] postData) {
        mUrl = url;
        mOriginalUrl = url;
        JSONObject c = command("post");
        put(c, "url", url);
        send(c, postData);
    }

    @Override
    public void loadData(String data, String mimeType, String encoding) {
        String mime = mimeType == null || mimeType.isEmpty() ? "text/html" : mimeType;
        boolean base64 = "base64".equalsIgnoreCase(encoding);
        loadUrl("data:" + mime + (base64 ? ";base64," : ",") + (data == null ? "" : data), null);
    }

    @Override
    public void loadDataWithBaseURL(String baseUrl, String data, String mimeType, String encoding,
            String historyUrl) {
        String mime = mimeType == null || mimeType.isEmpty() ? "text/html" : mimeType;
        byte[] body;
        if ("base64".equalsIgnoreCase(encoding)) {
            body = android.util.Base64.decode(data == null ? "" : data, android.util.Base64.DEFAULT);
        } else {
            body = (data == null ? "" : data).getBytes(StandardCharsets.UTF_8);
        }
        String base = baseUrl == null || baseUrl.startsWith("data:") ? null : baseUrl;
        mUrl = base != null ? base : "about:blank";
        mOriginalUrl = mUrl;
        JSONObject c = command("loadData");
        put(c, "baseUrl", base == null ? JSONObject.NULL : base);
        put(c, "mime", mime);
        if (historyUrl != null) put(c, "historyUrl", historyUrl);
        send(c, body);
    }

    @Override
    public void evaluateJavaScript(String script, ValueCallback<String> resultCallback) {
        JSONObject c = command("eval");
        put(c, "script", script == null ? "" : script);
        HostBridge.sendWithAnswer(c, r -> {
            if (resultCallback != null) {
                String v = r.optString("result", "null");
                HostBridge.main().post(() -> resultCallback.onReceiveValue(v));
            }
        });
    }

    @Override
    public void saveWebArchive(String filename) {}

    @Override
    public void saveWebArchive(String basename, boolean autoname, ValueCallback<String> callback) {
        if (callback != null) HostBridge.main().post(() -> callback.onReceiveValue(null));
    }

    @Override
    public void stopLoading() {
        send(command("stop"));
    }

    @Override
    public void reload() {
        send(command("reload"));
    }

    @Override
    public boolean canGoBack() {
        return mCanGoBack;
    }

    @Override
    public void goBack() {
        send(command("back"));
    }

    @Override
    public boolean canGoForward() {
        return mCanGoForward;
    }

    @Override
    public void goForward() {
        send(command("forward"));
    }

    @Override
    public boolean canGoBackOrForward(int steps) {
        if (steps == 0) return true;
        return steps < 0 ? mCanGoBack : mCanGoForward;
    }

    @Override
    public void goBackOrForward(int steps) {
        for (int i = 0; i < Math.abs(steps); i++) {
            send(command(steps < 0 ? "back" : "forward"));
        }
    }

    @Override
    public boolean isPrivateBrowsingEnabled() {
        return false;
    }

    @Override
    public boolean pageUp(boolean top) {
        evaluateJavaScript(top ? "window.scrollTo(0,0)" : "window.scrollBy(0,-window.innerHeight)",
                null);
        return true;
    }

    @Override
    public boolean pageDown(boolean bottom) {
        evaluateJavaScript(bottom ? "window.scrollTo(0,document.body.scrollHeight)"
                : "window.scrollBy(0,window.innerHeight)", null);
        return true;
    }

    @Override
    public void insertVisualStateCallback(long requestId, WebView.VisualStateCallback callback) {
        // The next frame is WebView2's; answered after the queued commands ran.
        evaluateJavaScript("0", v -> {
            if (callback != null) callback.onComplete(requestId);
        });
    }

    @Override
    public void clearView() {}

    @Override
    public Picture capturePicture() {
        return new Picture();
    }

    @Override
    public PrintDocumentAdapter createPrintDocumentAdapter(String documentName) {
        return new PagePrinter(this::pdf, documentName == null || documentName.isEmpty()
                ? "default" : documentName);
    }

    private void pdf(PrintAttributes paper, String pages, ValueCallback<Long> done) {
        JSONObject c = command("pdf");
        PrintAttributes.MediaSize size = paper.getMediaSize();
        PrintAttributes.Margins m = paper.getMinMargins();
        put(c, "width", size.getWidthMils() / 1000.0);
        put(c, "height", size.getHeightMils() / 1000.0);
        JSONArray margins = new JSONArray();
        for (int mils : m == null ? new int[4] : new int[] {m.getLeftMils(), m.getTopMils(),
                m.getRightMils(), m.getBottomMils()}) {
            margins.put((Object) (mils / 1000.0));
        }
        put(c, "margins", margins);
        put(c, "pages", pages);
        HostBridge.sendWithAnswer(c, r -> done.onReceiveValue(
                r.optBoolean("ok") ? (Long) r.optLong("token") : null));
    }

    @Override
    public float getScale() {
        return mContext.getResources().getDisplayMetrics().density;
    }

    @Override
    public void setInitialScale(int scaleInPercent) {}

    @Override
    public void invokeZoomPicker() {}

    @Override
    public WebView.HitTestResult getHitTestResult() {
        return new WebView.HitTestResult();
    }

    @Override
    public void requestFocusNodeHref(Message hrefMsg) {
        if (hrefMsg != null) hrefMsg.sendToTarget();
    }

    @Override
    public void requestImageRef(Message msg) {
        if (msg != null) msg.sendToTarget();
    }

    @Override
    public String getUrl() {
        return mUrl;
    }

    @Override
    public String getOriginalUrl() {
        return mOriginalUrl;
    }

    @Override
    public String getTitle() {
        return mTitle;
    }

    @Override
    public Bitmap getFavicon() {
        return null;
    }

    @Override
    public String getTouchIconUrl() {
        return null;
    }

    @Override
    public int getProgress() {
        return mProgress;
    }

    @Override
    public int getContentHeight() {
        float d = mContext.getResources().getDisplayMetrics().density;
        return Math.round(mWebView.getHeight() / d);
    }

    @Override
    public int getContentWidth() {
        float d = mContext.getResources().getDisplayMetrics().density;
        return Math.round(mWebView.getWidth() / d);
    }

    @Override
    public void pauseTimers() {}

    @Override
    public void resumeTimers() {}

    @Override
    public void onPause() {
        mPaused = true;
    }

    @Override
    public void onResume() {
        mPaused = false;
    }

    @Override
    public boolean isPaused() {
        return mPaused;
    }

    @Override
    public void freeMemory() {}

    @Override
    public void clearCache(boolean includeDiskFiles) {}

    @Override
    public void clearFormData() {}

    @Override
    public void clearHistory() {}

    @Override
    public void clearSslPreferences() {
        send(command("clearSsl"));
    }

    @Override
    public WebBackForwardList copyBackForwardList() {
        return mHistory.copy();
    }

    @Override
    public void setFindListener(WebView.FindListener listener) {}

    @Override
    public void findNext(boolean forward) {}

    @Override
    public int findAll(String find) {
        return 0;
    }

    @Override
    public void findAllAsync(String find) {}

    @Override
    public boolean showFindDialog(String text, boolean showIme) {
        return false;
    }

    @Override
    public void clearMatches() {}

    @Override
    public void documentHasImages(Message response) {
        if (response != null) response.sendToTarget();
    }

    @Override
    public void setWebViewClient(WebViewClient client) {
        mClient = client == null ? new WebViewClient() : client;
        updateOverride();
        updateIntercept();
    }

    @Override
    public WebViewClient getWebViewClient() {
        return mClient;
    }

    @Override
    public WebViewRenderProcess getWebViewRenderProcess() {
        return null;
    }

    @Override
    public void setWebViewRenderProcessClient(Executor executor,
            WebViewRenderProcessClient client) {
        mRenderExecutor = executor;
        mRenderClient = client;
    }

    @Override
    public WebViewRenderProcessClient getWebViewRenderProcessClient() {
        return mRenderClient;
    }

    @Override
    public void setDownloadListener(DownloadListener listener) {
        mDownloads = listener;
    }

    @Override
    public void setWebChromeClient(WebChromeClient client) {
        mChrome = client;
    }

    @Override
    public WebChromeClient getWebChromeClient() {
        return mChrome;
    }

    @Override
    public void setPictureListener(WebView.PictureListener listener) {}

    /** The public methods a page may call on an interface object. */
    private List<String> exposedMethods(Object obj) {
        List<String> names = new ArrayList<>();
        for (Method m : obj.getClass().getMethods()) {
            if (m.getDeclaringClass() == Object.class) continue;
            if (Modifier.isStatic(m.getModifiers())) continue;
            if (mRequireAnnotation && !m.isAnnotationPresent(JavascriptInterface.class)) continue;
            if (!names.contains(m.getName())) names.add(m.getName());
        }
        Collections.sort(names);
        return names;
    }

    @Override
    public void addJavascriptInterface(Object obj, String interfaceName) {
        if (obj == null || interfaceName == null) return;
        mInterfaces.put(interfaceName, obj);
        JSONObject c = command("addInterface");
        put(c, "name", interfaceName);
        put(c, "methods", new JSONArray(exposedMethods(obj)));
        send(c);
    }

    @Override
    public void removeJavascriptInterface(String interfaceName) {
        if (interfaceName == null) return;
        mInterfaces.remove(interfaceName);
        JSONObject c = command("removeInterface");
        put(c, "name", interfaceName);
        send(c);
    }

    @Override
    public WebMessagePort[] createWebMessageChannel() {
        return MessagePorts.createChannel();
    }

    @Override
    public void postMessageToMainFrame(WebMessage message, Uri targetOrigin) {
        if (mDestroyed) return;
        MessagePorts.postToMainFrame(mId, message, targetOrigin.toString());
    }

    @Override
    public WebSettings getSettings() {
        return mSettings;
    }

    @Override
    public void setMapTrackballToArrowKeys(boolean setMap) {}

    @Override
    public void flingScroll(int vx, int vy) {}

    @Override
    public View getZoomControls() {
        return null;
    }

    @Override
    public boolean canZoomIn() {
        return false;
    }

    @Override
    public boolean canZoomOut() {
        return false;
    }

    @Override
    public boolean zoomBy(float zoomFactor) {
        return false;
    }

    @Override
    public boolean zoomIn() {
        return false;
    }

    @Override
    public boolean zoomOut() {
        return false;
    }

    @Override
    public void dumpViewHierarchyWithProperties(BufferedWriter out, int level) {}

    @Override
    public View findHierarchyView(String className, int hashCode) {
        return null;
    }

    @Override
    public void setRendererPriorityPolicy(int rendererRequestedPriority,
            boolean waivedWhenNotVisible) {}

    @Override
    public int getRendererRequestedPriority() {
        return WebView.RENDERER_PRIORITY_IMPORTANT;
    }

    @Override
    public boolean getRendererPriorityWaivedWhenNotVisible() {
        return false;
    }

    @Override
    public ViewDelegate getViewDelegate() {
        return this;
    }

    @Override
    public ScrollDelegate getScrollDelegate() {
        return this;
    }

    @Override
    public void notifyFindDialogDismissed() {}

    // --- ViewDelegate ----------------------------------------------------------------

    @Override
    public boolean shouldDelayChildPressedState() {
        return true;
    }

    @Override
    public void onProvideVirtualStructure(android.view.ViewStructure structure) {}

    @Override
    public AccessibilityNodeProvider getAccessibilityNodeProvider() {
        return null;
    }

    @Override
    public void onInitializeAccessibilityNodeInfo(AccessibilityNodeInfo info) {}

    @Override
    public void onInitializeAccessibilityEvent(AccessibilityEvent event) {}

    @Override
    public boolean performAccessibilityAction(int action, Bundle arguments) {
        return mPrivate.super_performAccessibilityAction(action, arguments);
    }

    @Override
    public void setOverScrollMode(int mode) {}

    @Override
    public void setScrollBarStyle(int style) {}

    @Override
    public void onDrawVerticalScrollBar(Canvas canvas, Drawable scrollBar, int l, int t, int r,
            int b) {}

    @Override
    public void onOverScrolled(int scrollX, int scrollY, boolean clampedX, boolean clampedY) {}

    @Override
    public void onWindowVisibilityChanged(int visibility) {
        mWindowVisible = visibility == View.VISIBLE;
        updateBounds();
    }

    @Override
    public void onDraw(Canvas canvas) {
        // WebView2 draws the page in its own window above this View.
    }

    @Override
    public void setLayoutParams(ViewGroup.LayoutParams layoutParams) {
        mPrivate.super_setLayoutParams(layoutParams);
    }

    @Override
    public boolean performLongClick() {
        return mPrivate.super_performLongClick();
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        settingsChanged();
        updateBounds();
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        // The page decides what is editable; the IME gets plain text.
        outAttrs.inputType = android.text.InputType.TYPE_CLASS_TEXT;
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN;
        return new WebInput(mWebView, this);
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    /** A DevTools Input method with its parameters (the IME path). */
    void input(String method, JSONObject params) {
        JSONObject c = command("input");
        put(c, "method", method);
        put(c, "params", params.toString());
        send(c);
    }

    @Override
    public boolean onDragEvent(DragEvent event) {
        return false;
    }

    @Override
    public boolean onKeyMultiple(int keyCode, int repeatCount, KeyEvent event) {
        return false;
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        return false;
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        return false;
    }

    @Override
    public void onAttachedToWindow() {
        ViewTreeObserver o = mWebView.getViewTreeObserver();
        o.addOnPreDrawListener(mPreDraw);
        o.addOnScrollChangedListener(mScrolled);
        o.addOnGlobalLayoutListener(mLayout);
        updateBounds();
    }

    @Override
    public void onDetachedFromWindow() {
        ViewTreeObserver o = mWebView.getViewTreeObserver();
        o.removeOnPreDrawListener(mPreDraw);
        o.removeOnScrollChangedListener(mScrolled);
        o.removeOnGlobalLayoutListener(mLayout);
        // Hidden: no window shows it now.
        mLastBounds = "";
        JSONObject c = command("bounds");
        put(c, "bounds", boundsJson(0, 0, 0, 0, false, null));
        send(c);
    }

    @Override
    public void onVisibilityChanged(View changedView, int visibility) {
        updateBounds();
    }

    @Override
    public void onWindowFocusChanged(boolean hasWindowFocus) {}

    @Override
    public void onFocusChanged(boolean focused, int direction, Rect previouslyFocusedRect) {
        if (focused) send(command("focus"));
    }

    @Override
    public boolean setFrame(int left, int top, int right, int bottom) {
        boolean changed = mPrivate.super_setFrame(left, top, right, bottom);
        updateBounds();
        return changed;
    }

    @Override
    public void onSizeChanged(int w, int h, int ow, int oh) {
        updateBounds();
    }

    @Override
    public void onScrollChanged(int l, int t, int oldl, int oldt) {}

    /**
     * A key Android's input path delivers to this focused WebView (the
     * task window had Windows' keyboard focus): the page gets it as the
     * browser's own key event. Keys typed while the WebView's own window
     * has the focus go to WebView2 directly and never come here. System
     * keys (back, menu, volume) stay with the app.
     */
    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        JSONObject k = domKey(event);
        if (k == null || mDestroyed) return mPrivate.super_dispatchKeyEvent(event);
        if (event.getAction() == KeyEvent.ACTION_MULTIPLE) return true;
        JSONObject c = command("key");
        put(c, "down", event.getAction() == KeyEvent.ACTION_DOWN);
        for (java.util.Iterator<String> it = k.keys(); it.hasNext();) {
            String n = it.next();
            put(c, n, k.opt(n));
        }
        int m = 0;
        if (event.isAltPressed()) m |= 1;
        if (event.isCtrlPressed()) m |= 2;
        if (event.isMetaPressed()) m |= 4;
        if (event.isShiftPressed()) m |= 8;
        put(c, "modifiers", m);
        send(c);
        return true;
    }

    /** DOM key, code, text and Windows key code of an Android key, or null
     *  for a key the WebView does not take. */
    static JSONObject domKey(KeyEvent e) {
        int kc = e.getKeyCode();
        String key;
        String code = "";
        String text = "";
        int vk;
        switch (kc) {
            case KeyEvent.KEYCODE_DEL: key = "Backspace"; code = key; vk = 8; break;
            case KeyEvent.KEYCODE_FORWARD_DEL: key = "Delete"; code = key; vk = 46; break;
            case KeyEvent.KEYCODE_ENTER:
            case KeyEvent.KEYCODE_NUMPAD_ENTER: key = "Enter"; code = key; vk = 13; text = "\r"; break;
            case KeyEvent.KEYCODE_TAB: key = "Tab"; code = key; vk = 9; break;
            case KeyEvent.KEYCODE_ESCAPE: key = "Escape"; code = key; vk = 27; break;
            case KeyEvent.KEYCODE_DPAD_LEFT: key = "ArrowLeft"; code = key; vk = 37; break;
            case KeyEvent.KEYCODE_DPAD_UP: key = "ArrowUp"; code = key; vk = 38; break;
            case KeyEvent.KEYCODE_DPAD_RIGHT: key = "ArrowRight"; code = key; vk = 39; break;
            case KeyEvent.KEYCODE_DPAD_DOWN: key = "ArrowDown"; code = key; vk = 40; break;
            case KeyEvent.KEYCODE_MOVE_HOME: key = "Home"; code = key; vk = 36; break;
            case KeyEvent.KEYCODE_MOVE_END: key = "End"; code = key; vk = 35; break;
            case KeyEvent.KEYCODE_PAGE_UP: key = "PageUp"; code = key; vk = 33; break;
            case KeyEvent.KEYCODE_PAGE_DOWN: key = "PageDown"; code = key; vk = 34; break;
            default: {
                if (KeyEvent.isModifierKey(kc) || e.isSystem()) return null;
                int uc = e.getUnicodeChar(e.getMetaState());
                if (uc == 0 || (uc & android.view.KeyCharacterMap.COMBINING_ACCENT) != 0) return null;
                text = new String(Character.toChars(uc));
                key = text;
                if (kc >= KeyEvent.KEYCODE_A && kc <= KeyEvent.KEYCODE_Z) {
                    char l = (char) ('A' + kc - KeyEvent.KEYCODE_A);
                    code = "Key" + l;
                    vk = l;
                } else if (kc >= KeyEvent.KEYCODE_0 && kc <= KeyEvent.KEYCODE_9) {
                    code = "Digit" + (kc - KeyEvent.KEYCODE_0);
                    vk = '0' + kc - KeyEvent.KEYCODE_0;
                } else if (kc == KeyEvent.KEYCODE_SPACE) {
                    code = "Space";
                    vk = 32;
                } else {
                    vk = 0;
                }
                break;
            }
        }
        JSONObject o = new JSONObject();
        put(o, "key", key);
        put(o, "code", code);
        put(o, "text", text);
        put(o, "windowsKey", vk);
        return o;
    }

    @Override
    public boolean onTouchEvent(MotionEvent ev) {
        return false;
    }

    @Override
    public boolean onHoverEvent(MotionEvent event) {
        return false;
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent event) {
        return mPrivate.super_onGenericMotionEvent(event);
    }

    @Override
    public boolean onTrackballEvent(MotionEvent ev) {
        return false;
    }

    @Override
    public boolean requestFocus(int direction, Rect previouslyFocusedRect) {
        return mPrivate.super_requestFocus(direction, previouslyFocusedRect);
    }

    @Override
    public void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        // View's own measurement (WebView.onMeasure ran it): the page's
        // content size is not known here.
    }

    @Override
    public boolean requestChildRectangleOnScreen(View child, Rect rect, boolean immediate) {
        return false;
    }

    /**
     * The page's base color ({@code WebView.setBackgroundColor}), shown
     * where the page draws nothing: a banner's transparent page shows the
     * dialog below it. WebView2 takes only opaque or fully transparent
     * colors: a translucent one is shown opaque.
     */
    @Override
    public void setBackgroundColor(int color) {
        if (mBackground != null && mBackground == color) return;
        mBackground = color;
        settingsChanged();
    }

    @Override
    public void setLayerType(int layerType, Paint paint) {}

    @Override
    public void preDispatchDraw(Canvas canvas) {}

    @Override
    public void onStartTemporaryDetach() {}

    @Override
    public void onFinishTemporaryDetach() {}

    @Override
    public void onActivityResult(int requestCode, int resultCode, Intent data) {}

    @Override
    public Handler getHandler(Handler originalHandler) {
        return originalHandler;
    }

    @Override
    public View findFocus(View originalFocusedView) {
        return originalFocusedView;
    }

    // --- ScrollDelegate --------------------------------------------------------------

    @Override
    public int computeHorizontalScrollRange() {
        return mWebView.getWidth();
    }

    @Override
    public int computeHorizontalScrollOffset() {
        return 0;
    }

    @Override
    public int computeVerticalScrollRange() {
        return mWebView.getHeight();
    }

    @Override
    public int computeVerticalScrollOffset() {
        return 0;
    }

    @Override
    public int computeVerticalScrollExtent() {
        return mWebView.getHeight();
    }

    @Override
    public void computeScroll() {}

    // --- events (main thread) ----------------------------------------------------------

    /** Whether a navigation the page starts is offered to the app first. */
    private void updateOverride() {
        boolean ask = overrides(mClient.getClass(), WebViewClient.class,
                "shouldOverrideUrlLoading");
        if (ask == mAskOverride) return;
        mAskOverride = ask;
        JSONObject c = command("override");
        put(c, "ask", ask);
        send(c);
    }

    /**
     * Whether every request is offered to the app: its client overrides
     * shouldInterceptRequest (either overload) or onLoadResource, or a
     * service worker client intercepts. Otherwise only file:// requests
     * reach this side and the rest costs nothing.
     */
    synchronized void updateIntercept() {
        Class<?> k = mClient.getClass();
        mClientIntercepts = overrides(k, WebViewClient.class, "shouldInterceptRequest");
        mLoadResource = overrides(k, WebViewClient.class, "onLoadResource");
        boolean on = mClientIntercepts || mLoadResource || ServiceWorkers.intercepts();
        if (on == mIntercept) return;
        mIntercept = on;
        JSONObject c = command("intercept");
        put(c, "on", on);
        send(c);
    }

    /** Whether {@code c} (below {@code base}) declares a method {@code name}. */
    static boolean overrides(Class<?> c, Class<?> base, String name) {
        for (Class<?> k = c; k != null && k != base; k = k.getSuperclass()) {
            for (Method m : k.getDeclaredMethods()) {
                if (m.getName().equals(name)) return true;
            }
        }
        return false;
    }

    /** A request as the page made it (shouldInterceptRequest). */
    private static final class Offered implements WebResourceRequest {
        private final Uri mUrl;
        private final boolean mMainFrame;
        private final boolean mRedirect;
        private final boolean mGesture;
        private final String mMethod;
        private final Map<String, String> mHeaders;

        Offered(JSONObject e) {
            mUrl = Uri.parse(e.optString("url"));
            mMainFrame = e.optBoolean("mainFrame");
            mRedirect = e.optBoolean("redirect");
            mGesture = e.optBoolean("gesture");
            mMethod = e.optString("method", "GET");
            Map<String, String> h = new java.util.HashMap<>();
            JSONObject o = e.optJSONObject("headers");
            if (o != null) {
                for (java.util.Iterator<String> i = o.keys(); i.hasNext(); ) {
                    String k = i.next();
                    h.put(k, o.optString(k));
                }
            }
            mHeaders = Collections.unmodifiableMap(h);
        }

        @Override
        public Uri getUrl() {
            return mUrl;
        }

        @Override
        public boolean isForMainFrame() {
            return mMainFrame;
        }

        @Override
        public boolean isRedirect() {
            return mRedirect;
        }

        @Override
        public boolean hasGesture() {
            return mGesture;
        }

        @Override
        public String getMethod() {
            return mMethod;
        }

        @Override
        public Map<String, String> getRequestHeaders() {
            return mHeaders;
        }
    }

    private static final class Request implements WebResourceRequest {
        private final Uri mUrl;
        private final boolean mRedirect;
        private final boolean mGesture;

        Request(String url, boolean redirect, boolean gesture) {
            mUrl = Uri.parse(url == null ? "" : url);
            mRedirect = redirect;
            mGesture = gesture;
        }

        @Override
        public Uri getUrl() {
            return mUrl;
        }

        @Override
        public boolean isForMainFrame() {
            return true;
        }

        @Override
        public boolean isRedirect() {
            return mRedirect;
        }

        @Override
        public boolean hasGesture() {
            return mGesture;
        }

        @Override
        public String getMethod() {
            return "GET";
        }

        @Override
        public Map<String, String> getRequestHeaders() {
            return Collections.emptyMap();
        }
    }

    private static final class Error extends WebResourceError {
        private final int mCode;
        private final String mDescription;

        Error(int code, String description) {
            mCode = code;
            mDescription = description;
        }

        @Override
        public int getErrorCode() {
            return mCode;
        }

        @Override
        public CharSequence getDescription() {
            return mDescription;
        }
    }

    private static ConsoleMessage.MessageLevel level(String l) {
        switch (l) {
            case "WARNING":
                return ConsoleMessage.MessageLevel.WARNING;
            case "ERROR":
                return ConsoleMessage.MessageLevel.ERROR;
            case "DEBUG":
                return ConsoleMessage.MessageLevel.DEBUG;
            default:
                return ConsoleMessage.MessageLevel.LOG;
        }
    }

    /** A new document is in the view (JavaBridge thread). */
    void documentChanged() {
        mGeolocation.documentChanged();
    }

    /** What the log may say of a URL: its scheme and host, never its path. */
    private static String site(String url) {
        if (url == null) return "no URL";
        Uri u = Uri.parse(url);
        return u.getHost() == null ? u.getScheme() + ":" : u.getScheme() + "://" + u.getHost();
    }

    void onEvent(JSONObject e) {
        if (mDestroyed) return;
        String url = e.optString("url", null);
        switch (e.optString("ev")) {
            case "created":
                if (!e.optBoolean("ok")) {
                    Log.e(TAG, "WebView2 view not created: " + e.optString("error"));
                }
                break;
            case "pageStarted":
                mUrl = url;
                mProgress = 10;
                mClient.onPageStarted(mWebView, url, null);
                if (mChrome != null) mChrome.onProgressChanged(mWebView, 10);
                break;
            case "pageFinished":
                // The page shown (the one it was on when the navigation
                // became a download).
                if (url != null) mUrl = url;
                // A change of the fragment loads nothing.
                if (!e.optBoolean("inPage")) {
                    mProgress = 100;
                    if (mChrome != null) mChrome.onProgressChanged(mWebView, 100);
                }
                mClient.onPageFinished(mWebView, url);
                break;
            case "title":
                mTitle = e.optString("title");
                mHistory.title(mTitle);
                if (mChrome != null) mChrome.onReceivedTitle(mWebView, mTitle);
                break;
            case "history":
                mCanGoBack = e.optBoolean("back");
                mCanGoForward = e.optBoolean("forward");
                if (url != null) mUrl = url;
                mHistory.changed(url, mCanGoBack, mCanGoForward);
                mClient.doUpdateVisitedHistory(mWebView, url, false);
                break;
            case "historyList":
                mHistory.list(e);
                break;
            case "error":
                Log.w(TAG, "page of " + site(url) + " not loaded: "
                        + e.optString("description"));
                mClient.onReceivedError(mWebView, new Request(url, false, false),
                        new Error(e.optInt("code", WebViewClient.ERROR_UNKNOWN),
                                e.optString("description")));
                break;
            case "httpError": {
                int status = e.optInt("status");
                Log.w(TAG, "page of " + site(url) + " answered " + status);
                mClient.onReceivedHttpError(mWebView, new Request(url, false, false),
                        new WebResourceResponse(null, null, status, "Error", null, null));
                break;
            }
            case "override":
                shouldOverride(url, e.optBoolean("redirect"), e.optBoolean("gesture"));
                break;
            case "console": {
                ConsoleMessage m = new ConsoleMessage(e.optString("message"),
                        e.optString("source"), e.optInt("line"), level(e.optString("level")));
                if (mChrome == null || !mChrome.onConsoleMessage(m)) {
                    Log.i("chromium", "[INFO:CONSOLE(" + m.lineNumber() + ")] \"" + m.message()
                            + "\", source: " + m.sourceId() + " (" + m.lineNumber() + ")");
                }
                break;
            }
            case "download":
                if (mDownloads != null) {
                    mDownloads.onDownloadStart(url, mSettings.getUserAgentString(),
                            e.optString("disposition"), e.optString("mime"),
                            e.optLong("length"));
                }
                break;
            case "httpAuth":
                Authentication.httpAuth(mWebView, mClient, e);
                break;
            case "sslError":
                Authentication.sslError(mWebView, mClient, e);
                break;
            case "clientCert":
                Authentication.clientCert(mWebView, mClient, e);
                break;
            case "permission": {
                MediaPermission p = new MediaPermission(mContext, e, mPermissions::remove);
                mPermissions.add(p);
                if (mChrome == null) {
                    p.deny();
                } else {
                    mChrome.onPermissionRequest(p);
                }
                break;
            }
            case "permissionCanceled":
                permissionCanceled(e.optLong("request"));
                break;
            case "newWindow":
                createWindow(e.optLong("token"), e.optBoolean("gesture"));
                break;
            case "closeWindow":
                if (mChrome != null) mChrome.onCloseWindow(mWebView);
                break;
            case "backKey":
                backKey();
                break;
            case "processFailed":
                processFailed(e);
                break;
            default:
                break;
        }
    }

    /**
     * A process of the browser failed. The app hears of its page's only; one
     * that does not handle that (returns false) ends on Android. Here the
     * page is loaded again first, once, when its renderer alone is gone.
     */
    private void processFailed(JSONObject e) {
        String effect = e.optString("effect");
        if (effect.equals("unresponsive")) {
            WebViewRenderProcessClient client = mRenderClient;
            if (client != null) {
                Runnable r = () -> client.onRenderProcessUnresponsive(mWebView, null);
                if (mRenderExecutor != null) {
                    mRenderExecutor.execute(r);
                } else {
                    r.run();
                }
            }
            return;
        }
        if (!effect.equals("gone")) return;
        // Ended from outside (memory, a task manager) is no crash.
        boolean crashed = !e.optString("reason").equals("terminated");
        boolean handled = mClient.onRenderProcessGone(mWebView, new RenderProcessGoneDetail() {
            @Override
            public boolean didCrash() {
                return crashed;
            }

            @Override
            public int rendererPriorityAtExit() {
                return WebView.RENDERER_PRIORITY_IMPORTANT;
            }
        });
        if (handled || mDestroyed) return;
        long now = SystemClock.uptimeMillis();
        if (e.optString("what").equals("rendererExited")
                && (mReloadedAt == 0 || now - mReloadedAt > RELOAD_AGAIN_MS)) {
            mReloadedAt = now;
            Log.w(TAG, "the page's process is gone; loading the page again");
            reload();
            return;
        }
        throw new IllegalStateException("The WebView's page process is gone ("
                + e.optString("what") + ", " + e.optString("reason")
                + ") and onRenderProcessGone did not handle it");
    }

    /** The page that asked is gone before the app's answer. */
    private void permissionCanceled(long token) {
        for (MediaPermission p : mPermissions) {
            if (p.token() != token) continue;
            mPermissions.remove(p);
            p.cancel();
            if (mChrome != null) mChrome.onPermissionRequestCanceled(p);
            return;
        }
    }

    private void shouldOverride(String url, boolean redirect, boolean gesture) {
        boolean handled;
        try {
            handled = mClient.shouldOverrideUrlLoading(mWebView,
                    new Request(url, redirect, gesture));
        } catch (RuntimeException x) {
            Log.e(TAG, "shouldOverrideUrlLoading threw", x);
            throw x;
        }
        if (!handled) {
            JSONObject c = command("navigate");
            put(c, "url", url);
            send(c);
        }
    }

    // --- requests (JavaBridge thread) --------------------------------------------------

    private static String mimeOf(String path) {
        int dot = path.lastIndexOf('.');
        String ext = dot < 0 ? "" : path.substring(dot + 1).toLowerCase(java.util.Locale.ROOT);
        switch (ext) {
            case "html":
            case "htm":
                return "text/html";
            case "js":
            case "mjs":
                return "text/javascript";
            case "css":
                return "text/css";
            case "svg":
                return "image/svg+xml";
            case "json":
                return "application/json";
            default:
                break;
        }
        String m = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        return m == null ? "application/octet-stream" : m;
    }

    private static byte[] readAll(InputStream in) throws IOException {
        try (InputStream s = in) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[16384];
            int n;
            while ((n = s.read(buf)) > 0) out.write(buf, 0, n);
            return out.toByteArray();
        }
    }

    /**
     * A request offered to the app (on one of the WebView's IO threads, as
     * Android calls shouldInterceptRequest off the UI thread): first the
     * app's client (or, for a worker's request, its ServiceWorkerClient);
     * without its response a file:// request is served from the APK's
     * assets or the app's files, and any other request is left to
     * WebView2, which loads it from the network.
     */
    void serveResource(JSONObject e) {
        long token = e.optLong("token");
        String path = e.has("path") ? e.optString("path") : null;
        boolean answered = false;
        try {
            WebResourceResponse r = null;
            if (e.optBoolean("intercept")) {
                Offered req = new Offered(e);
                if (e.optBoolean("worker")) {
                    r = ServiceWorkers.intercept(req);
                } else {
                    WebViewClient client = mClient;
                    if (mClientIntercepts) r = client.shouldInterceptRequest(mWebView, req);
                    if (mLoadResource) {
                        String url = e.optString("url");
                        HostBridge.main().post(() -> client.onLoadResource(mWebView, url));
                    }
                }
            }
            if (r != null) {
                answered = true;
                Responses.send(token, r);
            } else if (path != null && e.optBoolean("script")
                    && !mSettings.getAllowFileAccessFromFileURLs()
                    && !mSettings.getAllowUniversalAccessFromFileURLs()) {
                // A file:// page's XHR or fetch of a file:// URL, which
                // Android refuses unless allowFileAccessFromFileURLs (or
                // universal access) is on: left to WebView2, which cannot
                // reach the file origin, so the page gets a network error
                // as on Android.
                answered = true;
                Responses.pass(token);
            } else if (path != null) {
                answered = true;
                serveFile(token, path);
            } else {
                answered = true;
                Responses.pass(token);
            }
        } finally {
            // The app's client threw: the page's request still ends (the
            // exception goes on to the thread, as on Android).
            if (!answered) Responses.pass(token);
        }
    }

    /** A file:// request: the APK's assets, or the app's files when file
     *  access is allowed. */
    private void serveFile(long token, String path) {
        InputStream in = null;
        try {
            if (path.startsWith("/android_asset/")) {
                in = mContext.getAssets().open(path.substring("/android_asset/".length()));
            } else if (!path.startsWith("/android_res/") && mSettings.getAllowFileAccess()) {
                in = new FileInputStream(path);
            }
        } catch (IOException | RuntimeException x) {
            in = null;
        }
        if (in == null) {
            Responses.send(token, 404, null, "text/plain", null, null, null, true);
        } else {
            Responses.send(token, 200, null, mimeOf(path), null, null, in, true);
        }
    }

    private static Object convert(Object v, Class<?> t) {
        boolean nul = v == null || v == JSONObject.NULL;
        if (t == String.class) {
            return nul ? null : String.valueOf(v);
        }
        if (t == boolean.class || t == Boolean.class) {
            return !nul && v instanceof Boolean && (Boolean) v;
        }
        Number n = v instanceof Number ? (Number) v : null;
        if (n == null && v instanceof String) {
            try {
                n = Double.valueOf((String) v);
            } catch (NumberFormatException x) {
                n = null;
            }
        }
        if (n == null) n = 0;
        if (t == int.class || t == Integer.class) return n.intValue();
        if (t == long.class || t == Long.class) return n.longValue();
        if (t == double.class || t == Double.class) return n.doubleValue();
        if (t == float.class || t == Float.class) return n.floatValue();
        if (t == short.class || t == Short.class) return n.shortValue();
        if (t == byte.class || t == Byte.class) return n.byteValue();
        if (t == char.class || t == Character.class) return (char) n.intValue();
        return nul ? null : v;
    }

    /** A JavaScript interface call; the page waits for the answer. */
    void callInterface(JSONObject e) {
        JSONObject result = new JSONObject();
        try {
            if ("__andruna".equals(e.optString("object"))) {
                internalCall(e);
                return;
            }
            Object obj = mInterfaces.get(e.optString("object"));
            JSONArray args = new JSONArray(e.optString("args", "[]"));
            Method target = null;
            if (obj != null) {
                for (Method m : obj.getClass().getMethods()) {
                    if (!m.getName().equals(e.optString("method"))) continue;
                    if (m.getDeclaringClass() == Object.class) continue;
                    if (mRequireAnnotation && !m.isAnnotationPresent(JavascriptInterface.class)) {
                        continue;
                    }
                    if (m.getParameterCount() == args.length()) {
                        target = m;
                        break;
                    }
                }
            }
            if (target == null) {
                put(result, "error", "Method not found");
            } else {
                Class<?>[] types = target.getParameterTypes();
                Object[] values = new Object[types.length];
                for (int i = 0; i < types.length; i++) {
                    values[i] = convert(args.opt(i), types[i]);
                }
                Object r = target.invoke(obj, values);
                if (target.getReturnType() != void.class) {
                    if (r == null) {
                        put(result, "value", JSONObject.NULL);
                    } else if (r instanceof String || r instanceof Number || r instanceof Boolean) {
                        put(result, "value", r);
                    } else if (r instanceof Character) {
                        put(result, "value", r.toString());
                    } else {
                        // Objects returned to the page are not injected.
                        put(result, "value", JSONObject.NULL);
                    }
                }
            }
        } catch (InvocationTargetException x) {
            Log.e(TAG, "JavaScript interface method threw", x.getCause());
            result = new JSONObject();
            put(result, "error", "Java exception was raised during method invocation");
        } catch (JSONException | IllegalAccessException | RuntimeException x) {
            result = new JSONObject();
            put(result, "error", String.valueOf(x));
        }
        JSONObject c = HostBridge.op("jsReply");
        put(c, "token", e.optLong("token"));
        put(c, "result", result.toString());
        HostBridge.send(c, null);
    }

    // --- new windows, the back key, the file chooser -----------------------------------

    /** window.open with multiple windows: the app's onCreateWindow gives a
     *  WebView (through WebViewTransport) or declines. */
    private void createWindow(long token, boolean gesture) {
        boolean handled = false;
        if (mChrome != null) {
            final WebView.WebViewTransport transport = mWebView.new WebViewTransport();
            Handler h = new Handler(android.os.Looper.getMainLooper(), m -> {
                answerNewWindow(token, transport.getWebView());
                return true;
            });
            handled = mChrome.onCreateWindow(mWebView, false, gesture,
                    Message.obtain(h, 0, transport));
        }
        if (!handled) answerNewWindow(token, null);
    }

    private void answerNewWindow(long token, WebView child) {
        JSONObject c = HostBridge.op("newWindow");
        put(c, "token", token);
        if (child != null && child.getWebViewProvider() instanceof WebViewImpl) {
            put(c, "view", ((WebViewImpl) child.getWebViewProvider()).mId);
        }
        HostBridge.send(c, null);
    }

    /** Alt+Left in the WebView's own window: Android's back key, through
     *  the window's input pipeline as the task window sends it. */
    private void backKey() {
        android.view.ViewRootImpl root = mWebView.getViewRootImpl();
        if (root == null) return;
        long now = android.os.SystemClock.uptimeMillis();
        for (int action : new int[] {KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP}) {
            root.dispatchInputEvent(new KeyEvent(now, now, action, KeyEvent.KEYCODE_BACK, 0, 0,
                    android.view.KeyCharacterMap.VIRTUAL_KEYBOARD, 0,
                    KeyEvent.FLAG_FROM_SYSTEM | KeyEvent.FLAG_VIRTUAL_HARD_KEY,
                    android.view.InputDevice.SOURCE_KEYBOARD));
        }
    }

    private static final class ChooserParams extends WebChromeClient.FileChooserParams {
        private final String[] mAccept;
        private final boolean mMultiple;
        private final boolean mCapture;

        ChooserParams(String accept, boolean multiple, boolean capture) {
            List<String> a = new ArrayList<>();
            for (String s : accept.split(",")) {
                if (!s.trim().isEmpty()) a.add(s.trim());
            }
            mAccept = a.toArray(new String[0]);
            mMultiple = multiple;
            mCapture = capture;
        }

        @Override
        public int getMode() {
            return mMultiple ? MODE_OPEN_MULTIPLE : MODE_OPEN;
        }

        @Override
        public String[] getAcceptTypes() {
            return mAccept.length == 0 ? new String[] {""} : mAccept.clone();
        }

        @Override
        public boolean isCaptureEnabled() {
            return mCapture;
        }

        @Override
        public CharSequence getTitle() {
            return null;
        }

        @Override
        public String getFilenameHint() {
            return null;
        }

        @Override
        public Intent createIntent() {
            Intent i = new Intent(Intent.ACTION_GET_CONTENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            String type = mAccept.length == 1 && mAccept[0].contains("/") ? mAccept[0] : "*/*";
            i.setType(type);
            if (mMultiple) i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            return i;
        }
    }

    /** Calls of the provider's own page scripts (object __andruna). */
    private void internalCall(JSONObject e) {
        long token = e.optLong("token");
        if ("geolocation".equals(e.optString("method"))) {
            JSONArray geo;
            try {
                geo = new JSONArray(e.optString("args", "[]"));
            } catch (JSONException x) {
                geo = new JSONArray();
            }
            String origin = e.optString("origin", "");
            mGeolocation.call(origin.isEmpty() ? null : origin, geo,
                    result -> replyJs(token, result));
            return;
        }
        if (!"chooseFile".equals(e.optString("method"))) {
            replyJs(token, "{\"error\":\"unknown\"}");
            return;
        }
        JSONArray args;
        try {
            args = new JSONArray(e.optString("args", "[]"));
        } catch (JSONException x) {
            args = new JSONArray();
        }
        ChooserParams params = new ChooserParams(args.optString(0, ""), args.optBoolean(1),
                args.optString(2, "").length() > 0);
        HostBridge.main().post(() -> {
            boolean shown = false;
            if (mChrome != null && !mDestroyed) {
                shown = mChrome.onShowFileChooser(mWebView,
                        uris -> HostBridge.javaBridge().post(() -> replyFiles(token, uris)),
                        params);
            }
            if (!shown) replyFiles(token, null);
        });
    }

    private void replyJs(long token, String result) {
        JSONObject c = HostBridge.op("jsReply");
        put(c, "token", token);
        put(c, "result", result);
        HostBridge.send(c, null);
    }

    /** The chosen files' names, types and bytes for the page. */
    private void replyFiles(long token, Uri[] uris) {
        JSONArray files = new JSONArray();
        if (uris != null) {
            for (Uri u : uris) {
                if (u == null) continue;
                try {
                    String name = u.getLastPathSegment();
                    if ("content".equals(u.getScheme())) {
                        try (android.database.Cursor cur = mContext.getContentResolver().query(u,
                                new String[] {android.provider.OpenableColumns.DISPLAY_NAME},
                                null, null, null)) {
                            if (cur != null && cur.moveToFirst() && !cur.isNull(0)) {
                                name = cur.getString(0);
                            }
                        }
                    }
                    String mime = mContext.getContentResolver().getType(u);
                    if (mime == null) mime = mimeOf(name == null ? "" : name);
                    byte[] data = readAll(mContext.getContentResolver().openInputStream(u));
                    JSONObject f = new JSONObject();
                    put(f, "name", name == null ? "file" : name);
                    put(f, "mime", mime);
                    put(f, "data", android.util.Base64.encodeToString(data,
                            android.util.Base64.NO_WRAP));
                    files.put(f);
                } catch (IOException | RuntimeException x) {
                    Log.w(TAG, "chosen file not readable: " + u, x);
                }
            }
        }
        JSONObject r = new JSONObject();
        put(r, "value", files);
        replyJs(token, r.toString());
    }
}