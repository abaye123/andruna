/*
 * WebSettings of one WebView (ADR 0116).
 */
package org.andruna.webkit;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.res.Configuration;
import android.content.res.TypedArray;
import android.os.Build;
import android.webkit.WebSettings;

/**
 * Android's defaults. JavaScript, the user agent, zoom and debugging reach
 * WebView2 ({@link WebViewImpl#settingsChanged}); file access is enforced
 * where the app's files are served ({@link WebViewImpl#serveResource});
 * the others are kept and reported back (WebView2 has no counterpart or
 * applies its own).
 */
final class Settings extends WebSettings {
    private final Runnable mChanged;

    private boolean mJavaScript;
    private String mUserAgent;
    private boolean mSupportZoom = true;
    private boolean mBuiltInZoom;
    private boolean mDisplayZoom = true;
    private boolean mAllowFileAccess;
    private boolean mAllowContentAccess = true;
    private boolean mFileAccessFromFileUrls;
    private boolean mUniversalAccessFromFileUrls;
    private boolean mDomStorage;
    private boolean mDatabase;
    private String mDatabasePath = "";
    private volatile boolean mGeolocation = true;
    private boolean mMediaGesture = true;
    private boolean mOverview;
    private boolean mWideViewPort;
    private boolean mMultipleWindows;
    private boolean mJsOpenWindows;
    private boolean mLoadsImages = true;
    private boolean mBlockImages;
    private boolean mBlockLoads;
    private boolean mSaveFormData = true;
    private boolean mSavePassword;
    private boolean mThirdPartyCookies;
    private boolean mOffscreenPreRaster;
    private boolean mSafeBrowsing = true;
    private boolean mVideoOverlay;
    private boolean mNavDump;
    private boolean mLightTouch;
    private boolean mSmoothTransition;
    private boolean mOverscrollBackground;
    private boolean mAlgorithmicDarkening;
    private int mForceDark = FORCE_DARK_AUTO;
    private int mForceDarkBehavior = DARK_STRATEGY_PREFER_WEB_THEME;
    private final int mTarget;
    private int mTextZoom = 100;
    private int mMinFont = 8;
    private int mMinLogicalFont = 8;
    private int mDefaultFont = 16;
    private int mDefaultFixedFont = 13;
    private int mCacheMode = LOAD_DEFAULT;
    private int mMixedContent = MIXED_CONTENT_NEVER_ALLOW;
    private int mDisabledMenuItems = MENU_ITEM_NONE;
    private int mUserAgentKind;
    private String mStandardFont = "sans-serif";
    private String mFixedFont = "monospace";
    private String mSansSerifFont = "sans-serif";
    private String mSerifFont = "serif";
    private String mCursiveFont = "cursive";
    private String mFantasyFont = "fantasy";
    private String mEncoding = "UTF-8";
    private ZoomDensity mZoomDensity = ZoomDensity.MEDIUM;
    private LayoutAlgorithm mLayout = LayoutAlgorithm.NARROW_COLUMNS;
    private PluginState mPlugins = PluginState.OFF;

    Settings(Context context, Runnable changed) {
        mChanged = changed;
        ApplicationInfo ai = context.getApplicationInfo();
        int target = ai == null ? Build.VERSION_CODES.CUR_DEVELOPMENT : ai.targetSdkVersion;
        mTarget = target;
        // File access is off by default from Android 11 on.
        mAllowFileAccess = target < Build.VERSION_CODES.R;
        mMixedContent = target < Build.VERSION_CODES.LOLLIPOP
                ? MIXED_CONTENT_ALWAYS_ALLOW : MIXED_CONTENT_NEVER_ALLOW;
        mThirdPartyCookies = target < Build.VERSION_CODES.LOLLIPOP;
        mFileAccessFromFileUrls = target < Build.VERSION_CODES.JELLY_BEAN;
        mUniversalAccessFromFileUrls = target < Build.VERSION_CODES.JELLY_BEAN;
    }

    private void changed() {
        mChanged.run();
    }

    // --- reaching WebView2 -------------------------------------------------------

    @Override
    public synchronized void setJavaScriptEnabled(boolean flag) {
        if (mJavaScript == flag) return;
        mJavaScript = flag;
        changed();
    }

    @Override
    public synchronized boolean getJavaScriptEnabled() {
        return mJavaScript;
    }

    @Override
    public synchronized void setUserAgentString(String ua) {
        mUserAgent = (ua == null || ua.isEmpty()) ? null : ua;
        changed();
    }

    @Override
    public synchronized String getUserAgentString() {
        return mUserAgent != null ? mUserAgent : Provider.defaultUserAgent();
    }

    @Override
    public synchronized void setSupportZoom(boolean support) {
        mSupportZoom = support;
        changed();
    }

    @Override
    public synchronized boolean supportZoom() {
        return mSupportZoom;
    }

    @Override
    public synchronized void setBuiltInZoomControls(boolean enabled) {
        mBuiltInZoom = enabled;
        changed();
    }

    @Override
    public synchronized boolean getBuiltInZoomControls() {
        return mBuiltInZoom;
    }

    synchronized boolean zoomEnabled() {
        return mSupportZoom && mBuiltInZoom;
    }

    @Override
    public synchronized void setAllowFileAccess(boolean allow) {
        mAllowFileAccess = allow;
    }

    @Override
    public synchronized boolean getAllowFileAccess() {
        return mAllowFileAccess;
    }

    // --- kept and reported ---------------------------------------------------------

    @Override
    public void setNavDump(boolean enabled) {
        mNavDump = enabled;
    }

    @Override
    public boolean getNavDump() {
        return mNavDump;
    }

    @Override
    public void setMediaPlaybackRequiresUserGesture(boolean require) {
        mMediaGesture = require;
    }

    @Override
    public boolean getMediaPlaybackRequiresUserGesture() {
        return mMediaGesture;
    }

    @Override
    public void setDisplayZoomControls(boolean enabled) {
        mDisplayZoom = enabled;
    }

    @Override
    public boolean getDisplayZoomControls() {
        return mDisplayZoom;
    }

    @Override
    public void setAllowContentAccess(boolean allow) {
        mAllowContentAccess = allow;
    }

    @Override
    public boolean getAllowContentAccess() {
        return mAllowContentAccess;
    }

    @Override
    public void setLoadWithOverviewMode(boolean overview) {
        mOverview = overview;
    }

    @Override
    public boolean getLoadWithOverviewMode() {
        return mOverview;
    }

    @Override
    public void setEnableSmoothTransition(boolean enable) {
        mSmoothTransition = enable;
    }

    @Override
    public boolean enableSmoothTransition() {
        return mSmoothTransition;
    }

    @Override
    public void setUseWebViewBackgroundForOverscrollBackground(boolean view) {
        mOverscrollBackground = view;
    }

    @Override
    public boolean getUseWebViewBackgroundForOverscrollBackground() {
        return mOverscrollBackground;
    }

    @Override
    public void setSaveFormData(boolean save) {
        mSaveFormData = save;
    }

    @Override
    public boolean getSaveFormData() {
        return mSaveFormData;
    }

    @Override
    public void setSavePassword(boolean save) {
        mSavePassword = save;
    }

    @Override
    public boolean getSavePassword() {
        return mSavePassword;
    }

    @Override
    public synchronized void setTextZoom(int textZoom) {
        mTextZoom = textZoom;
    }

    @Override
    public synchronized int getTextZoom() {
        return mTextZoom;
    }

    @Override
    public void setAcceptThirdPartyCookies(boolean accept) {
        mThirdPartyCookies = accept;
    }

    @Override
    public boolean getAcceptThirdPartyCookies() {
        return mThirdPartyCookies;
    }

    @Override
    public void setDefaultZoom(ZoomDensity zoom) {
        mZoomDensity = zoom;
    }

    @Override
    public ZoomDensity getDefaultZoom() {
        return mZoomDensity;
    }

    @Override
    public void setLightTouchEnabled(boolean enabled) {
        mLightTouch = enabled;
    }

    @Override
    public boolean getLightTouchEnabled() {
        return mLightTouch;
    }

    @Override
    public void setUserAgent(int ua) {
        mUserAgentKind = ua;
    }

    @Override
    public int getUserAgent() {
        return mUserAgentKind;
    }

    @Override
    public void setUseWideViewPort(boolean use) {
        mWideViewPort = use;
    }

    @Override
    public boolean getUseWideViewPort() {
        return mWideViewPort;
    }

    @Override
    public synchronized void setSupportMultipleWindows(boolean support) {
        mMultipleWindows = support;
        changed();
    }

    @Override
    public synchronized boolean supportMultipleWindows() {
        return mMultipleWindows;
    }

    @Override
    public void setLayoutAlgorithm(LayoutAlgorithm l) {
        mLayout = l;
    }

    @Override
    public LayoutAlgorithm getLayoutAlgorithm() {
        return mLayout;
    }

    @Override
    public void setStandardFontFamily(String font) {
        mStandardFont = font;
    }

    @Override
    public String getStandardFontFamily() {
        return mStandardFont;
    }

    @Override
    public void setFixedFontFamily(String font) {
        mFixedFont = font;
    }

    @Override
    public String getFixedFontFamily() {
        return mFixedFont;
    }

    @Override
    public void setSansSerifFontFamily(String font) {
        mSansSerifFont = font;
    }

    @Override
    public String getSansSerifFontFamily() {
        return mSansSerifFont;
    }

    @Override
    public void setSerifFontFamily(String font) {
        mSerifFont = font;
    }

    @Override
    public String getSerifFontFamily() {
        return mSerifFont;
    }

    @Override
    public void setCursiveFontFamily(String font) {
        mCursiveFont = font;
    }

    @Override
    public String getCursiveFontFamily() {
        return mCursiveFont;
    }

    @Override
    public void setFantasyFontFamily(String font) {
        mFantasyFont = font;
    }

    @Override
    public String getFantasyFontFamily() {
        return mFantasyFont;
    }

    @Override
    public void setMinimumFontSize(int size) {
        mMinFont = size;
    }

    @Override
    public int getMinimumFontSize() {
        return mMinFont;
    }

    @Override
    public void setMinimumLogicalFontSize(int size) {
        mMinLogicalFont = size;
    }

    @Override
    public int getMinimumLogicalFontSize() {
        return mMinLogicalFont;
    }

    @Override
    public void setDefaultFontSize(int size) {
        mDefaultFont = size;
    }

    @Override
    public int getDefaultFontSize() {
        return mDefaultFont;
    }

    @Override
    public void setDefaultFixedFontSize(int size) {
        mDefaultFixedFont = size;
    }

    @Override
    public int getDefaultFixedFontSize() {
        return mDefaultFixedFont;
    }

    @Override
    public void setLoadsImagesAutomatically(boolean flag) {
        mLoadsImages = flag;
    }

    @Override
    public boolean getLoadsImagesAutomatically() {
        return mLoadsImages;
    }

    @Override
    public void setBlockNetworkImage(boolean flag) {
        mBlockImages = flag;
    }

    @Override
    public boolean getBlockNetworkImage() {
        return mBlockImages;
    }

    @Override
    public void setBlockNetworkLoads(boolean flag) {
        mBlockLoads = flag;
    }

    @Override
    public boolean getBlockNetworkLoads() {
        return mBlockLoads;
    }

    /**
     * file:// pages may read any origin: the host lifts the CORS checks of
     * their requests ({@code universalAccess}).
     */
    @Override
    public synchronized void setAllowUniversalAccessFromFileURLs(boolean flag) {
        if (mUniversalAccessFromFileUrls == flag) return;
        mUniversalAccessFromFileUrls = flag;
        changed();
    }

    @Override
    public synchronized boolean getAllowUniversalAccessFromFileURLs() {
        return mUniversalAccessFromFileUrls;
    }

    /** file:// pages may read other file:// URLs with XHR and fetch (served on this side). */
    @Override
    public synchronized void setAllowFileAccessFromFileURLs(boolean flag) {
        mFileAccessFromFileUrls = flag;
    }

    @Override
    public synchronized boolean getAllowFileAccessFromFileURLs() {
        return mFileAccessFromFileUrls;
    }

    @Override
    public void setPluginsEnabled(boolean flag) {
        mPlugins = flag ? PluginState.ON : PluginState.OFF;
    }

    @Override
    public boolean getPluginsEnabled() {
        return mPlugins == PluginState.ON;
    }

    @Override
    public void setPluginState(PluginState state) {
        mPlugins = state;
    }

    @Override
    public PluginState getPluginState() {
        return mPlugins;
    }

    @Override
    public void setDatabasePath(String databasePath) {
        mDatabasePath = databasePath;
    }

    @Override
    public String getDatabasePath() {
        return mDatabasePath;
    }

    @Override
    public void setGeolocationDatabasePath(String databasePath) {}

    @Override
    public void setDatabaseEnabled(boolean flag) {
        mDatabase = flag;
    }

    @Override
    public boolean getDatabaseEnabled() {
        return mDatabase;
    }

    @Override
    public void setDomStorageEnabled(boolean flag) {
        mDomStorage = flag;
    }

    @Override
    public boolean getDomStorageEnabled() {
        return mDomStorage;
    }

    @Override
    public void setGeolocationEnabled(boolean flag) {
        mGeolocation = flag;
    }

    /** setGeolocationEnabled (WebSettings has no getter). */
    boolean geolocationEnabled() {
        return mGeolocation;
    }

    @Override
    public void setJavaScriptCanOpenWindowsAutomatically(boolean flag) {
        mJsOpenWindows = flag;
    }

    @Override
    public boolean getJavaScriptCanOpenWindowsAutomatically() {
        return mJsOpenWindows;
    }

    @Override
    public void setDefaultTextEncodingName(String encoding) {
        mEncoding = encoding;
    }

    @Override
    public String getDefaultTextEncodingName() {
        return mEncoding;
    }

    @Override
    public void setNeedInitialFocus(boolean flag) {}

    @Override
    public void setRenderPriority(RenderPriority priority) {}

    @Override
    public void setCacheMode(int mode) {
        mCacheMode = mode;
    }

    @Override
    public int getCacheMode() {
        return mCacheMode;
    }

    @Override
    public void setMixedContentMode(int mode) {
        mMixedContent = mode;
    }

    @Override
    public int getMixedContentMode() {
        return mMixedContent;
    }

    @Override
    public void setVideoOverlayForEmbeddedEncryptedVideoEnabled(boolean flag) {
        mVideoOverlay = flag;
    }

    @Override
    public boolean getVideoOverlayForEmbeddedEncryptedVideoEnabled() {
        return mVideoOverlay;
    }

    @Override
    public void setOffscreenPreRaster(boolean enabled) {
        mOffscreenPreRaster = enabled;
    }

    @Override
    public boolean getOffscreenPreRaster() {
        return mOffscreenPreRaster;
    }

    @Override
    public void setSafeBrowsingEnabled(boolean enabled) {
        mSafeBrowsing = enabled;
    }

    @Override
    public boolean getSafeBrowsingEnabled() {
        return mSafeBrowsing;
    }

    @Override
    public void setDisabledActionModeMenuItems(int menuItems) {
        mDisabledMenuItems = menuItems;
    }

    @Override
    public int getDisabledActionModeMenuItems() {
        return mDisabledMenuItems;
    }

    // --- darkening (ADR 0227) ------------------------------------------------------

    /** androidx's DARK_STRATEGY_USER_AGENT_DARKENING_ONLY. */
    static final int DARK_STRATEGY_USER_AGENT = 0;
    /** androidx's DARK_STRATEGY_WEB_THEME_DARKENING_ONLY. */
    static final int DARK_STRATEGY_WEB_THEME = 1;
    /** androidx's DARK_STRATEGY_PREFER_WEB_THEME_OVER_USER_AGENT_DARKENING. */
    static final int DARK_STRATEGY_PREFER_WEB_THEME = 2;

    /** {@link #darkening}: pages see {@code prefers-color-scheme: dark}. */
    static final int DARK_SCHEME = 1;
    /** {@link #darkening}: pages without a dark color scheme are darkened. */
    static final int AUTO_DARK = 2;

    /**
     * From Android 13 on (target 33+): pages of an app with a dark theme
     * are darkened when this allows it; off by default.
     */
    @Override
    public synchronized void setAlgorithmicDarkeningAllowed(boolean allow) {
        if (mAlgorithmicDarkening == allow) return;
        mAlgorithmicDarkening = allow;
        changed();
    }

    @Override
    public synchronized boolean isAlgorithmicDarkeningAllowed() {
        return mAlgorithmicDarkening;
    }

    /** Below target 33 only (ignored from 33 on, as on Android). */
    @Override
    public synchronized void setForceDark(int forceDark) {
        if (mForceDark == forceDark) return;
        mForceDark = forceDark;
        changed();
    }

    @Override
    public synchronized int getForceDark() {
        return mForceDark;
    }

    /** androidx's setForceDarkStrategy (FORCE_DARK_STRATEGY), below target 33. */
    synchronized void setForceDarkBehavior(int behavior) {
        if (mForceDarkBehavior == behavior) return;
        mForceDarkBehavior = behavior;
        changed();
    }

    synchronized int getForceDarkBehavior() {
        return mForceDarkBehavior;
    }

    /**
     * What the pages of a WebView in {@code context} get: {@link #DARK_SCHEME}
     * and {@link #AUTO_DARK} bits.
     */
    synchronized int darkening(Context context) {
        return darkening(mTarget, darkTheme(context), systemDarkens(context),
                mAlgorithmicDarkening, mForceDark, mForceDarkBehavior);
    }

    /**
     * Android's rules. Target 33+: the theme decides the scheme
     * ({@code isLightTheme}), and algorithmic darkening needs the app's
     * permission too. Below 33: the force dark setting decides
     * ({@code FORCE_DARK_AUTO}: when the app's theme is dark or the system
     * darkens the app's views), and the strategy whether that is the web
     * theme, darkening or both.
     */
    static int darkening(int target, boolean darkTheme, boolean systemDarkens,
            boolean allowed, int forceDark, int behavior) {
        if (target >= Build.VERSION_CODES.TIRAMISU) {
            if (!darkTheme) return 0;
            return DARK_SCHEME | (allowed ? AUTO_DARK : 0);
        }
        boolean dark;
        switch (forceDark) {
            case FORCE_DARK_ON:
                dark = true;
                break;
            case FORCE_DARK_OFF:
                dark = false;
                break;
            default:
                dark = darkTheme || systemDarkens;
                break;
        }
        if (!dark) return 0;
        switch (behavior) {
            case DARK_STRATEGY_USER_AGENT:
                return AUTO_DARK;
            case DARK_STRATEGY_WEB_THEME:
                return DARK_SCHEME;
            default:
                return DARK_SCHEME | AUTO_DARK;
        }
    }

    /** The theme says it is dark ({@code isLightTheme} false). */
    static boolean darkTheme(Context context) {
        TypedArray a = context.obtainStyledAttributes(new int[] {android.R.attr.isLightTheme});
        try {
            return a.hasValue(0) && !a.getBoolean(0, true);
        } finally {
            a.recycle();
        }
    }

    /**
     * The system darkens the app's views (Android 10's force dark): night
     * mode, a light theme and {@code forceDarkAllowed}.
     */
    static boolean systemDarkens(Context context) {
        int night = context.getResources().getConfiguration().uiMode
                & Configuration.UI_MODE_NIGHT_MASK;
        if (night != Configuration.UI_MODE_NIGHT_YES) return false;
        TypedArray a = context.obtainStyledAttributes(
                new int[] {android.R.attr.isLightTheme, android.R.attr.forceDarkAllowed});
        try {
            return a.getBoolean(0, true) && a.getBoolean(1, false);
        } finally {
            a.recycle();
        }
    }
}
