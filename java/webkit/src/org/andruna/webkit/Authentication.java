/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import android.net.http.SslCertificate;
import android.net.http.SslError;
import android.util.Base64;
import android.util.Log;
import android.webkit.ClientCertRequest;
import android.webkit.HttpAuthHandler;
import android.webkit.SslErrorHandler;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.security.PrivateKey;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;

import javax.security.auth.x500.X500Principal;

/**
 * What a page's server asks of the browser, asked of the app as Android's
 * WebView asks it (ADR 0214): HTTP authentication, certificate errors and
 * client certificates. The host holds the request until the app answers;
 * WebViewClient's defaults cancel, as on Android. Every handler answers
 * once; later calls are ignored.
 */
final class Authentication {
    private static final String TAG = HostBridge.TAG;

    /**
     * Hosts and ports whose client certificate request the app canceled
     * ({@code ClientCertRequest.cancel}): later requests continue without
     * a certificate and are not offered again, until
     * {@code WebView.clearClientCertPreferences}. For the process, as
     * Chromium keeps them.
     */
    private static final Set<String> sCertDenied = ConcurrentHashMap.newKeySet();

    private Authentication() {}

    static void clearClientCertPreferences() {
        sCertDenied.clear();
    }

    private static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }

    /** A request for credentials (HTTP 401 or 407): onReceivedHttpAuthRequest. */
    static void httpAuth(WebView view, WebViewClient client, JSONObject e) {
        HttpAuth handler = new HttpAuth(e.optLong("token"), e.optBoolean("first", true));
        client.onReceivedHttpAuthRequest(view, handler, e.optString("host"),
                e.optString("realm"));
    }

    private static final class HttpAuth extends HttpAuthHandler {
        private final long mToken;
        private final boolean mFirst;
        private boolean mAnswered;

        HttpAuth(long token, boolean first) {
            mToken = token;
            mFirst = first;
        }

        /** Stored credentials may be used: no credentials were refused yet. */
        @Override
        public boolean useHttpAuthUsernamePassword() {
            return mFirst;
        }

        @Override
        public void proceed(String username, String password) {
            if (username == null || password == null) {
                answer(null, null);
            } else {
                answer(username, password);
            }
        }

        /** The server's own response (its 401 page) loads. */
        @Override
        public void cancel() {
            answer(null, null);
        }

        private synchronized void answer(String username, String password) {
            if (mAnswered) return;
            mAnswered = true;
            JSONObject c = HostBridge.op("httpAuth");
            put(c, "token", mToken);
            if (username != null) {
                put(c, "user", username);
                put(c, "password", password);
            }
            HostBridge.send(c, null);
        }
    }

    /** A certificate WebView2 does not trust: onReceivedSslError. */
    static void sslError(WebView view, WebViewClient client, JSONObject e) {
        String url = e.optString("url");
        SslCertificate certificate = certificate(e.optString("certificate"));
        SslError error = new SslError(e.optInt("error", SslError.SSL_INVALID), certificate, url);
        client.onReceivedSslError(view, new Ssl(e.optLong("token")), error);
    }

    /** The server certificate of a PEM block, or null. */
    static SslCertificate certificate(String pem) {
        X509Certificate x = x509(pem);
        return x == null ? null : new SslCertificate(x);
    }

    static X509Certificate x509(String pem) {
        if (pem == null || pem.isEmpty()) return null;
        try {
            String b64 = pem.replaceAll("-----[A-Z ]+-----", "").replaceAll("\\s", "");
            byte[] der = Base64.decode(b64, Base64.DEFAULT);
            return (X509Certificate) CertificateFactory.getInstance("X.509")
                    .generateCertificate(new ByteArrayInputStream(der));
        } catch (Exception x) {
            Log.w(TAG, "server certificate not read: " + x);
            return null;
        }
    }

    private static final class Ssl extends SslErrorHandler {
        private final long mToken;
        private boolean mAnswered;

        Ssl(long token) {
            mToken = token;
        }

        /** Loads it anyway; kept for the host and certificate until
         *  {@code clearSslPreferences}, as on Android. */
        @Override
        public void proceed() {
            answer(true);
        }

        @Override
        public void cancel() {
            answer(false);
        }

        private synchronized void answer(boolean proceed) {
            if (mAnswered) return;
            mAnswered = true;
            JSONObject c = HostBridge.op("sslError");
            put(c, "token", mToken);
            put(c, "proceed", proceed);
            HostBridge.send(c, null);
        }
    }

    /** A server that asks for a client certificate: onReceivedClientCertRequest. */
    static void clientCert(WebView view, WebViewClient client, JSONObject e) {
        Cert request = new Cert(e);
        if (sCertDenied.contains(request.key())) {
            request.answer(false);
            return;
        }
        client.onReceivedClientCertRequest(view, request);
    }

    private static final class Cert extends ClientCertRequest {
        private final long mToken;
        private final String mHost;
        private final int mPort;
        private final X500Principal[] mPrincipals;
        private boolean mAnswered;

        Cert(JSONObject e) {
            mToken = e.optLong("token");
            mHost = e.optString("host");
            mPort = e.optInt("port", -1);
            List<X500Principal> p = new ArrayList<>();
            JSONArray a = e.optJSONArray("principals");
            for (int i = 0; a != null && i < a.length(); i++) {
                try {
                    p.add(new X500Principal(Base64.decode(a.optString(i), Base64.DEFAULT)));
                } catch (IllegalArgumentException x) {
                    Log.w(TAG, "certificate authority name not read: " + x);
                }
            }
            mPrincipals = p.isEmpty() ? null : p.toArray(new X500Principal[0]);
        }

        String key() {
            return mHost + ":" + mPort;
        }

        /** WebView2 does not report the key types the server accepts. */
        @Override
        public String[] getKeyTypes() {
            return null;
        }

        @Override
        public X500Principal[] getPrincipals() {
            return mPrincipals == null ? null : mPrincipals.clone();
        }

        @Override
        public String getHost() {
            return mHost;
        }

        @Override
        public int getPort() {
            return mPort;
        }

        /**
         * WebView2 presents only certificates whose private key is in
         * Windows' certificate store, never a key the app holds: the
         * request fails (ERROR_FAILED_SSL_HANDSHAKE) rather than reach the
         * server without the certificate the app chose.
         */
        @Override
        public void proceed(PrivateKey privateKey, X509Certificate[] chain) {
            if (privateKey == null || chain == null || chain.length == 0) {
                answer(false);
                return;
            }
            Log.w(TAG, "a client certificate held by the app cannot be presented by WebView2;"
                    + " the request to " + key() + " fails");
            answer(true);
        }

        /** Continues without a certificate, this time only. */
        @Override
        public void ignore() {
            answer(false);
        }

        /** Continues without a certificate; later requests of the host
         *  and port too, without asking. */
        @Override
        public void cancel() {
            sCertDenied.add(key());
            answer(false);
        }

        synchronized void answer(boolean abort) {
            if (mAnswered) return;
            mAnswered = true;
            JSONObject c = HostBridge.op("clientCert");
            put(c, "token", mToken);
            put(c, "abort", abort);
            HostBridge.send(c, null);
        }
    }
}
