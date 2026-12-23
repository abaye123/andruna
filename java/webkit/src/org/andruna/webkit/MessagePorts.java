/*
 * WebMessage channels between an app and the pages of its WebViews
 * (ADR 0117).
 */
package org.andruna.webkit;

import android.os.Handler;
import android.util.Log;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;

import org.json.JSONArray;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * The channels of {@code WebView.createWebMessageChannel}. A channel is two
 * {@link End}s; each is held by the app (a {@link Port}), by a document in
 * a view (a real MessagePort there, named to the host by an unguessable
 * name), or by a message on its way. A message posted on one end goes to
 * wherever the other end is, so any end can move: both to pages, or one a
 * page made to the app.
 *
 * <p>As on Android a port waits with its messages until a callback is set,
 * and one that posted or has a callback cannot be sent any more. Methods
 * may be called on any thread.
 */
final class MessagePorts {
    private static final String TAG = HostBridge.TAG;
    private static final Object sLock = new Object();
    /** The ends pages hold, by name. */
    private static final Map<String, End> sPages = new HashMap<>();
    private static final SecureRandom sRandom = new SecureRandom();

    private MessagePorts() {}

    private static final class End {
        End peer;
        /** The app's port, when the app holds this end. */
        Port port;
        /** The view and the port's name there, when a page holds it. */
        int view;
        String name;
        boolean closed;
        /** What came before the app set a callback. */
        final ArrayDeque<Message> waiting = new ArrayDeque<>();
    }

    private static final class Message {
        final String data;
        final List<End> ends;

        Message(String data, List<End> ends) {
            this.data = data;
            this.ends = ends;
        }
    }

    private static End[] entangled() {
        End a = new End();
        End b = new End();
        a.peer = b;
        b.peer = a;
        return new End[] {a, b};
    }

    static WebMessagePort[] createChannel() {
        End[] c = entangled();
        return new WebMessagePort[] {new Port(c[0]), new Port(c[1])};
    }

    /** {@code WebView.postWebMessage}: to the document of {@code view} if
     *  its origin is {@code origin}. */
    static void postToMainFrame(int view, WebMessage message, String origin) {
        synchronized (sLock) {
            List<End> ends = take(message.getPorts(), null);
            JSONObject c = HostBridge.op("postMessage");
            Json.put(c, "origin", origin);
            toView(view, c, new Message(message.getData(), ends));
        }
    }

    // --- under sLock --------------------------------------------------------------------

    /** Takes the ports a message carries out of the app's hands. */
    private static List<End> take(WebMessagePort[] ports, Port source) {
        if (ports == null || ports.length == 0) return Collections.emptyList();
        Set<Object> seen = Collections.newSetFromMap(new IdentityHashMap<>());
        for (WebMessagePort p : ports) {
            Port port = (Port) p;
            if (port == source) {
                throw new IllegalStateException("Source port cannot be transferred");
            }
            port.checkOpen();
            if (!seen.add(port)) {
                throw new IllegalStateException("Port is already closed or transferred");
            }
            if (port.mStarted) throw new IllegalStateException("Port is already started");
        }
        List<End> ends = new ArrayList<>();
        for (WebMessagePort p : ports) {
            Port port = (Port) p;
            port.mTransferred = true;
            port.mEnd.port = null;
            ends.add(port.mEnd);
        }
        return ends;
    }

    private static void deliver(End to, Message m) {
        if (to.closed) {
            for (End e : m.ends) close(e);
        } else if (to.name != null) {
            JSONObject c = HostBridge.op("portMessage");
            Json.put(c, "port", to.name);
            toView(to.view, c, m);
        } else if (to.port != null && to.port.mCallback != null) {
            to.port.dispatch(m);
        } else {
            to.waiting.add(m);
        }
    }

    /** Sends a message with its ports to a document of {@code view}. */
    private static void toView(int view, JSONObject c, Message m) {
        JSONArray names = new JSONArray();
        for (End e : m.ends) {
            byte[] r = new byte[16];
            sRandom.nextBytes(r);
            StringBuilder name = new StringBuilder();
            for (byte b : r) name.append(String.format(java.util.Locale.ROOT, "%02x", b));
            e.view = view;
            e.name = name.toString();
            sPages.put(e.name, e);
            names.put(e.name);
        }
        Json.put(c, "id", view);
        Json.put(c, "ports", names);
        String data = m.data == null ? "" : m.data;
        HostBridge.send(c, Json.text(data).getBytes(StandardCharsets.UTF_8));
        for (End e : m.ends) {
            // What was posted on the other end before this one moved.
            for (Message w; (w = e.waiting.poll()) != null; ) deliver(e, w);
            if (e.peer.closed) releasePage(e);
        }
    }

    /** The app closes an end, or its message was not delivered. */
    private static void close(End e) {
        e.closed = true;
        for (Message w; (w = e.waiting.poll()) != null; ) {
            for (End x : w.ends) close(x);
        }
        if (e.peer.name != null) releasePage(e.peer);
    }

    /** The other end is closed: the page's port has nobody to talk to. */
    private static void releasePage(End e) {
        if (sPages.remove(e.name) == null) return;
        e.closed = true;
        JSONObject c = HostBridge.op("portClose");
        Json.put(c, "id", e.view);
        Json.put(c, "port", e.name);
        HostBridge.send(c, null);
    }

    // --- events of the host (its reader thread, in order) -----------------------------------

    /** A page posted on a port it holds. */
    static void received(int view, JSONObject e) {
        synchronized (sLock) {
            End from = sPages.get(e.optString("port"));
            if (from == null || from.view != view) return;
            List<End> ends = new ArrayList<>();
            JSONArray names = e.optJSONArray("ports");
            for (int i = 0; names != null && i < names.length(); i++) {
                String name = names.optString(i);
                if (sPages.containsKey(name)) return;
                // The page keeps its port's own channel; this one carries
                // it to the app.
                End[] c = entangled();
                c[0].view = view;
                c[0].name = name;
                sPages.put(name, c[0]);
                ends.add(c[1]);
            }
            if (e.isNull("data")) {
                Log.w(TAG, "a page's message that is not a string is dropped");
                for (End x : ends) close(x);
                return;
            }
            deliver(from.peer, new Message(Json.parse(e.optString("data")), ends));
        }
    }

    /** The document that held these ports is gone (or never took them). */
    static void pagesClosed(int view, JSONObject e) {
        JSONArray names = e.optJSONArray("ports");
        synchronized (sLock) {
            for (int i = 0; names != null && i < names.length(); i++) {
                End end = sPages.get(names.optString(i));
                if (end == null || end.view != view) continue;
                sPages.remove(end.name);
                end.closed = true;
            }
        }
    }

    /** A view is destroyed, with its document's ports. */
    static void viewDestroyed(int view) {
        synchronized (sLock) {
            sPages.values().removeIf(e -> {
                if (e.view != view) return false;
                e.closed = true;
                return true;
            });
        }
    }

    // --- the app's port ------------------------------------------------------------------

    private static final class Port extends WebMessagePort {
        final End mEnd;
        boolean mClosed;
        boolean mTransferred;
        /** It posted or has a callback: it stays with the app. */
        boolean mStarted;
        WebMessageCallback mCallback;
        private Handler mHandler;

        Port(End end) {
            mEnd = end;
            end.port = this;
        }

        void checkOpen() {
            if (mClosed || mTransferred) {
                throw new IllegalStateException("Port is already closed or transferred");
            }
        }

        @Override
        public void postMessage(WebMessage message) {
            synchronized (sLock) {
                checkOpen();
                List<End> ends = take(message.getPorts(), this);
                mStarted = true;
                deliver(mEnd.peer, new Message(message.getData(), ends));
            }
        }

        @Override
        public void close() {
            synchronized (sLock) {
                if (mTransferred) throw new IllegalStateException("Port is already transferred");
                if (mClosed) return;
                mClosed = true;
                MessagePorts.close(mEnd);
            }
        }

        @Override
        public void setWebMessageCallback(WebMessageCallback callback) {
            setWebMessageCallback(callback, null);
        }

        @Override
        public void setWebMessageCallback(WebMessageCallback callback, Handler handler) {
            synchronized (sLock) {
                checkOpen();
                mStarted = true;
                mCallback = callback;
                mHandler = handler == null ? HostBridge.main() : handler;
                if (callback == null) return;
                for (Message m; (m = mEnd.waiting.poll()) != null; ) dispatch(m);
            }
        }

        void dispatch(Message m) {
            WebMessageCallback callback = mCallback;
            WebMessagePort[] ports = null;
            if (!m.ends.isEmpty()) {
                ports = new WebMessagePort[m.ends.size()];
                for (int i = 0; i < ports.length; i++) ports[i] = new Port(m.ends.get(i));
            }
            WebMessage message = new WebMessage(m.data, ports);
            mHandler.post(() -> {
                synchronized (sLock) {
                    if (mClosed) return;
                }
                callback.onMessage(this, message);
            });
        }
    }
}
