/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import android.app.ActivityThread;
import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;
import android.webkit.WebViewDatabase;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * WebViewDatabase: the HTTP authentication credentials apps store
 * ({@code setHttpAuthUsernamePassword}, also through the WebView's
 * deprecated methods) are kept in the app's own preferences, as Android's
 * WebView keeps them in the app's data, until the app clears them or its
 * data goes. They are the app's: the provider never sends them by itself;
 * the app reads them in {@code onReceivedHttpAuthRequest}. WebView2 keeps
 * form and password data itself; none is reported.
 */
final class Database extends WebViewDatabase {
    private static final String PREFS = "AndrunaWebViewHttpAuth";

    private SharedPreferences mPrefs;

    private synchronized SharedPreferences prefs() {
        if (mPrefs == null) {
            Application app = ActivityThread.currentApplication();
            if (app == null) return null;
            mPrefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        }
        return mPrefs;
    }

    private static String key(String host, String realm) {
        return new JSONArray().put(String.valueOf(host)).put(String.valueOf(realm)).toString();
    }

    @Override
    public boolean hasUsernamePassword() {
        return false;
    }

    @Override
    public void clearUsernamePassword() {}

    @Override
    public boolean hasHttpAuthUsernamePassword() {
        SharedPreferences p = prefs();
        return p != null && !p.getAll().isEmpty();
    }

    @Override
    public void clearHttpAuthUsernamePassword() {
        SharedPreferences p = prefs();
        if (p != null) p.edit().clear().commit();
    }

    @Override
    public void setHttpAuthUsernamePassword(String host, String realm, String username,
            String password) {
        SharedPreferences p = prefs();
        if (p == null || host == null || realm == null) return;
        p.edit().putString(key(host, realm),
                new JSONArray().put(username == null ? JSONObject.NULL : username)
                        .put(password == null ? JSONObject.NULL : password).toString())
                .commit();
    }

    @Override
    public String[] getHttpAuthUsernamePassword(String host, String realm) {
        SharedPreferences p = prefs();
        if (p == null || host == null || realm == null) return null;
        String v = p.getString(key(host, realm), null);
        if (v == null) return null;
        try {
            JSONArray a = new JSONArray(v);
            return new String[] {a.isNull(0) ? null : a.getString(0),
                    a.isNull(1) ? null : a.getString(1)};
        } catch (JSONException e) {
            return null;
        }
    }

    @Override
    public boolean hasFormData() {
        return false;
    }

    @Override
    public void clearFormData() {}
}
