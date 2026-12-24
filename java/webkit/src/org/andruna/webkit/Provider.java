/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.webkit.CookieManager;
import android.webkit.GeolocationPermissions;
import android.webkit.ServiceWorkerController;
import android.webkit.TokenBindingService;
import android.webkit.TracingController;
import android.webkit.ValueCallback;
import android.webkit.WebIconDatabase;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewDatabase;
import android.webkit.WebViewDelegate;
import android.webkit.WebViewFactoryProvider;
import android.webkit.WebViewProvider;

import java.util.List;

/**
 * The {@link WebViewFactoryProvider} that {@code WebViewFactory} loads from
 * /system/framework/andruna-webkit.jar: every WebView is a WebView2 view
 * of the host in this process.
 */
public final class Provider implements WebViewFactoryProvider {
    private static volatile String sUserAgent;
    private static volatile WebViewDelegate sDelegate;
    static volatile boolean sDebugging;

    private final WebViewDelegate mDelegate;
    private final Statics mStatics = new StaticsImpl();
    private CookieManager mCookies;
    private WebViewDatabase mDatabase;
    private final WebStorage mStorage = new WebStorage();
    private final GeoPermissions mGeolocation = new GeoPermissions();

    private Provider(WebViewDelegate delegate) {
        mDelegate = delegate;
    }

    /** What {@code WebViewFactory} calls (the provider's static factory). */
    public static Provider create(WebViewDelegate delegate) {
        sDelegate = delegate;
        return new Provider(delegate);
    }

    /** What the app gave {@code WebView.setDataDirectorySuffix}, or null. */
    static String dataDirectorySuffix() {
        WebViewDelegate d = sDelegate;
        return d != null ? d.getDataDirectorySuffix() : null;
    }

    WebViewDelegate delegate() {
        return mDelegate;
    }

    /**
     * Android WebView's user agent with the installed WebView2's version.
     * WebViewFactory creates the provider only when the update service
     * names a provider package, that is with a WebView2 runtime, so the
     * placeholder version is not reached in practice.
     */
    static String defaultUserAgent() {
        String ua = sUserAgent;
        if (ua != null) return ua;
        // The provider package's versionName (RuntimeInfo, ADR 0144).
        String version = RuntimeInfo.version();
        if (version == null) version = "0.0.0.0";
        ua = "Mozilla/5.0 (Linux; Android " + Build.VERSION.RELEASE + "; " + Build.MODEL
                + " Build/" + Build.ID + "; wv) AppleWebKit/537.36 (KHTML, like Gecko)"
                + " Version/4.0 Chrome/" + version + " Mobile Safari/537.36";
        sUserAgent = ua;
        return ua;
    }

    private static final class StaticsImpl implements Statics {
        @Override
        public String findAddress(String addr) {
            return null;
        }

        @Override
        public String getDefaultUserAgent(Context context) {
            return defaultUserAgent();
        }

        @Override
        public void freeMemoryForTests() {}

        @Override
        public void setWebContentsDebuggingEnabled(boolean enable) {
            sDebugging = enable;
        }

        @Override
        public void clearClientCertPreferences(Runnable onCleared) {
            Authentication.clearClientCertPreferences();
            if (onCleared != null) HostBridge.main().post(onCleared);
        }

        @Override
        public void enableSlowWholeDocumentDraw() {}

        @Override
        public Uri[] parseFileChooserResult(int resultCode, Intent intent) {
            if (intent == null || resultCode != android.app.Activity.RESULT_OK) return null;
            Uri u = intent.getData();
            return u == null ? null : new Uri[] {u};
        }

        @Override
        public void initSafeBrowsing(Context context, ValueCallback<Boolean> callback) {
            if (callback != null) HostBridge.main().post(() -> callback.onReceiveValue(false));
        }

        @Override
        public void setSafeBrowsingWhitelist(List<String> hosts,
                ValueCallback<Boolean> callback) {
            if (callback != null) HostBridge.main().post(() -> callback.onReceiveValue(false));
        }

        @Override
        public Uri getSafeBrowsingPrivacyPolicyUrl() {
            return null;
        }
    }

    @Override
    public Statics getStatics() {
        return mStatics;
    }

    @Override
    public WebViewProvider createWebView(WebView webView, WebView.PrivateAccess privateAccess) {
        return new WebViewImpl(this, webView, privateAccess);
    }

    @Override
    public GeolocationPermissions getGeolocationPermissions() {
        return mGeolocation;
    }

    /** The geolocation decisions apps retained for origins. */
    GeoPermissions geolocation() {
        return mGeolocation;
    }

    @Override
    public synchronized CookieManager getCookieManager() {
        if (mCookies == null) mCookies = new Cookies();
        return mCookies;
    }

    @Override
    public TokenBindingService getTokenBindingService() {
        return null;
    }

    @Override
    public TracingController getTracingController() {
        return Unsupported.TRACING;
    }

    @Override
    public ServiceWorkerController getServiceWorkerController() {
        return ServiceWorkers.INSTANCE;
    }

    @Override
    public WebIconDatabase getWebIconDatabase() {
        return null;
    }

    @Override
    public WebStorage getWebStorage() {
        return mStorage;
    }

    @Override
    public synchronized WebViewDatabase getWebViewDatabase(Context context) {
        if (mDatabase == null) mDatabase = new Database();
        return mDatabase;
    }

    @Override
    public ClassLoader getWebViewClassLoader() {
        return Provider.class.getClassLoader();
    }
}
