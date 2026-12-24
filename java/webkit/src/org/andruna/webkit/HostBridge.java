/*
 * The Java side of andruna-webview (ADR 0116): commands to the WebView2
 * host and the event loop that dispatches its events.
 */
package org.andruna.webkit;

import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Log;
import android.webkit.ValueCallback;

import org.json.JSONException;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Talks to the host in andruna-app (crates/andruna-webview) through two
 * natives of libandruna_webview.so. Commands are JSON objects with an
 * {@code op}; events are JSON objects with an {@code ev}. One reader thread
 * takes the events: those of a view go to the main thread, JavaScript
 * interface requests to the "JavaBridge" thread (where Android runs
 * JavaScript interface methods), requests offered to the app (resource) to
 * a few IO threads (Android calls shouldInterceptRequest off the UI
 * thread), answers to waiting calls complete their callbacks.
 */
final class HostBridge {
    static final String TAG = "AndrunaWebView";

    static {
        System.loadLibrary("andruna_webview");
    }

    private static native byte[] nativeCall(byte[] json, byte[] data);

    private static native byte[] nativeNext(int timeoutMs);

    private static final ConcurrentHashMap<Integer, WebViewImpl> sViews =
            new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<Long, ValueCallback<JSONObject>> sWaiting =
            new ConcurrentHashMap<>();
    private static final AtomicInteger sNextView = new AtomicInteger(1);
    private static final AtomicLong sNextToken = new AtomicLong(1);
    private static Handler sMain;
    private static Handler sJavaBridge;
    /** The threads requests are offered to the app on (Android calls
     *  shouldInterceptRequest on its IO threads, several at a time). */
    private static ExecutorService sIo;
    private static Thread sReader;

    private HostBridge() {}

    static int newViewId() {
        return sNextView.getAndIncrement();
    }

    static long newToken() {
        return sNextToken.getAndIncrement();
    }

    static void register(int id, WebViewImpl view) {
        start();
        sViews.put(id, view);
    }

    static void unregister(int id) {
        sViews.remove(id);
    }

    /** A query the host answers at once (version). */
    static JSONObject query(JSONObject command) {
        byte[] r = nativeCall(command.toString().getBytes(StandardCharsets.UTF_8), null);
        if (r == null) return new JSONObject();
        try {
            return new JSONObject(new String(r, StandardCharsets.UTF_8));
        } catch (JSONException e) {
            return new JSONObject();
        }
    }

    /** Queues a command for the host; {@code data} is its payload or null. */
    static void send(JSONObject command, byte[] data) {
        byte[] r = call(command, data);
        if (r != null) {
            Log.w(TAG, "command refused: " + new String(r, StandardCharsets.UTF_8));
        }
    }

    /** Sends a command; the host's immediate answer, or null. */
    static byte[] call(JSONObject command, byte[] data) {
        start();
        return nativeCall(command.toString().getBytes(StandardCharsets.UTF_8), data);
    }

    /** The next bytes of the PDF made for {@code token} (command
     *  {@code pdf}); null at its end, or when the rest is dropped. */
    static byte[] pdf(long token, boolean drop) {
        JSONObject c = op("pdfRead");
        try {
            c.put("token", token);
            c.put("drop", drop);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
        return call(c, null);
    }

    /** A service worker client was set: every view offers its requests
     *  again or no longer. */
    static void interceptChanged() {
        main().post(() -> {
            for (WebViewImpl v : sViews.values()) v.updateIntercept();
        });
    }

    /** Sends a command with a fresh token; {@code done} gets the answer. */
    static void sendWithAnswer(JSONObject command, ValueCallback<JSONObject> done) {
        long token = newToken();
        try {
            command.put("token", token);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
        sWaiting.put(token, done);
        send(command, null);
    }

    static JSONObject op(String name) {
        JSONObject o = new JSONObject();
        try {
            o.put("op", name);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
        return o;
    }

    /** The thread JavaScript interface methods and file reads run on. */
    static Handler javaBridge() {
        start();
        return sJavaBridge;
    }

    static Handler main() {
        start();
        return sMain;
    }

    private static synchronized void start() {
        if (sReader != null) return;
        // The suffix cannot change any more: WebView refuses it once a
        // provider is there.
        String suffix = Provider.dataDirectorySuffix();
        DataDirLock.take(suffix);
        if (suffix != null) {
            JSONObject c = op("profile");
            try {
                c.put("suffix", suffix);
            } catch (JSONException e) {
                throw new IllegalStateException(e);
            }
            nativeCall(c.toString().getBytes(StandardCharsets.UTF_8), null);
        }
        sMain = new Handler(Looper.getMainLooper());
        HandlerThread bridge = new HandlerThread("JavaBridge");
        bridge.start();
        sJavaBridge = new Handler(bridge.getLooper());
        AtomicInteger io = new AtomicInteger(1);
        sIo = Executors.newFixedThreadPool(4, r -> {
            Thread t = new Thread(r, "AndrunaWebViewIO-" + io.getAndIncrement());
            t.setDaemon(true);
            return t;
        });
        sReader = new Thread(HostBridge::readLoop, "AndrunaWebViewEvents");
        sReader.setDaemon(true);
        sReader.start();
    }

    private static void readLoop() {
        while (true) {
            byte[] b = nativeNext(1000);
            if (b == null) continue;
            JSONObject e;
            try {
                e = new JSONObject(new String(b, StandardCharsets.UTF_8));
            } catch (JSONException x) {
                Log.w(TAG, "bad event", x);
                continue;
            }
            dispatch(e);
        }
    }

    private static void dispatch(JSONObject e) {
        String ev = e.optString("ev");
        // Answers to the Java side's commands carry its token; events that
        // ask the Java side carry a token of the host's.
        if (e.has("token") && !asksJava(ev)) {
            ValueCallback<JSONObject> cb = sWaiting.remove(e.optLong("token"));
            if (cb != null) {
                cb.onReceiveValue(e);
                return;
            }
        }
        final WebViewImpl view = sViews.get(e.optInt("id", -1));
        if (view == null) {
            if (ev.equals("resource") || ev.equals("jsCall")) {
                // The view is gone: let the page's request end.
                answerMissing(e);
            }
            return;
        }
        switch (ev) {
            case "resource":
                sIo.execute(() -> view.serveResource(e));
                break;
            case "jsCall":
                sJavaBridge.post(() -> view.callInterface(e));
                break;
            case "document":
                // In order with the page's calls, which the new document may
                // make while the main thread is still busy.
                sJavaBridge.post(view::documentChanged);
                break;
            case "portMessage":
                // Its port's callback has a handler of its own.
                MessagePorts.received(e.optInt("id"), e);
                break;
            case "portsClosed":
                MessagePorts.pagesClosed(e.optInt("id"), e);
                break;
            default:
                sMain.post(() -> view.onEvent(e));
                break;
        }
    }

    private static boolean asksJava(String ev) {
        switch (ev) {
            case "resource":
            case "jsCall":
            case "newWindow":
            case "httpAuth":
            case "sslError":
            case "clientCert":
            case "permission":
                return true;
            default:
                return false;
        }
    }

    private static void answerMissing(JSONObject e) {
        JSONObject c;
        if (e.optString("ev").equals("resource")) {
            c = op("resource");
            try {
                c.put("token", e.optLong("token"));
                c.put("status", 404);
                c.put("mime", "text/plain");
            } catch (JSONException x) {
                return;
            }
        } else {
            c = op("jsReply");
            try {
                c.put("token", e.optLong("token"));
                c.put("result", "{\"error\":\"the WebView is gone\"}");
            } catch (JSONException x) {
                return;
            }
        }
        send(c, null);
    }
}
