/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import android.app.ActivityThread;
import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;
import android.webkit.GeolocationPermissions;
import android.webkit.ValueCallback;

import java.util.HashSet;
import java.util.Set;

/**
 * The geolocation decisions an app retained for origins
 * ({@code GeolocationPermissions.Callback.invoke} with {@code retain}),
 * as Android's WebView keeps them: in the app's own preferences, so they
 * last until the app clears them or its data goes. A retained decision
 * answers the origin's later requests without asking the app.
 */
final class GeoPermissions extends GeolocationPermissions {
    private static final String PREFS = "AndrunaWebViewGeolocation";

    private SharedPreferences mPrefs;

    private synchronized SharedPreferences prefs() {
        if (mPrefs == null) {
            Application app = ActivityThread.currentApplication();
            if (app == null) return null;
            mPrefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        }
        return mPrefs;
    }

    /** The retained decision for {@code origin}, or null when there is none. */
    Boolean decision(String origin) {
        SharedPreferences p = prefs();
        if (p == null || origin == null || !p.contains(origin)) return null;
        return p.getBoolean(origin, false);
    }

    void retain(String origin, boolean allow) {
        SharedPreferences p = prefs();
        if (p != null && origin != null) p.edit().putBoolean(origin, allow).apply();
    }

    @Override
    public void getOrigins(ValueCallback<Set<String>> callback) {
        if (callback == null) return;
        Set<String> origins = new HashSet<>();
        SharedPreferences p = prefs();
        if (p != null) origins.addAll(p.getAll().keySet());
        HostBridge.main().post(() -> callback.onReceiveValue(origins));
    }

    @Override
    public void getAllowed(String origin, ValueCallback<Boolean> callback) {
        if (callback == null) return;
        boolean allowed = Boolean.TRUE.equals(decision(origin));
        HostBridge.main().post(() -> callback.onReceiveValue(allowed));
    }

    @Override
    public void clear(String origin) {
        SharedPreferences p = prefs();
        if (p != null && origin != null) p.edit().remove(origin).apply();
    }

    @Override
    public void allow(String origin) {
        retain(origin, true);
    }

    @Override
    public void clearAll() {
        SharedPreferences p = prefs();
        if (p != null) p.edit().clear().apply();
    }
}
