/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import android.content.Context;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.location.LocationRequest;
import android.os.SystemClock;
import android.util.Log;
import android.webkit.GeolocationPermissions;
import android.webkit.WebChromeClient;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executor;
import java.util.function.Consumer;
import java.util.function.Supplier;

/**
 * {@code navigator.geolocation} of one WebView's pages (ADR 0117): the
 * provider's page script asks here (object {@code __andruna}, method
 * {@code geolocation}) instead of WebView2 asking Windows.
 *
 * <p>Permission is decided as Android's WebView decides it: refused when
 * the WebView's geolocation setting is off; a decision the app retained
 * for the origin answers at once; otherwise the app's
 * {@code WebChromeClient.onGeolocationPermissionsShowPrompt} decides, and
 * without a client that overrides it the request is refused. A grant lasts
 * for the document (Chromium asks again after a navigation).
 *
 * <p>Positions come from the app's own {@link LocationManager}, so the
 * app's location permission, approximate location, a location chosen for
 * the app and the location indicator all apply (ADR 0136, 0145); an app
 * without the permission gets no position, as Chromium's location
 * provider on Android reports a SecurityException.
 */
final class Geolocation {
    private static final String TAG = HostBridge.TAG;
    /** How long a watch poll waits for the next position before it is answered empty. */
    private static final long POLL_MS = 25_000;
    /** How often a watched provider is asked for positions. */
    private static final long WATCH_INTERVAL_MS = 1_000;

    private final Context mContext;
    private final Settings mSettings;
    private final Supplier<WebChromeClient> mChrome;
    private final GeoPermissions mRetained;
    private final Executor mExecutor = r -> HostBridge.javaBridge().post(r);

    /** Origins the app allowed for the current document. */
    private final Set<String> mAllowed = new HashSet<>();
    /** Requests waiting for the app's answer, by origin. */
    private final Map<String, List<Consumer<Boolean>>> mAsking = new HashMap<>();

    // The watch state: touched on the JavaBridge thread only.
    private final Set<Integer> mWatches = new HashSet<>();
    private final List<Poll> mPolls = new ArrayList<>();
    private LocationListener mListener;
    private boolean mListeningHigh;
    private Location mLast;
    private long mSeq;

    private static final class Poll {
        final long after;
        final long due;
        final Consumer<String> reply;

        Poll(long after, Consumer<String> reply) {
            this.after = after;
            this.due = SystemClock.uptimeMillis() + POLL_MS;
            this.reply = reply;
        }
    }

    Geolocation(Context context, Settings settings, Supplier<WebChromeClient> chrome,
            GeoPermissions retained) {
        mContext = context;
        mSettings = settings;
        mChrome = chrome;
        mRetained = retained;
    }

    /**
     * One call of the page script: {@code args} is {@code ["permit"]},
     * {@code ["get", high, maximumAge]}, {@code ["watch", id, high, seq]}
     * or {@code ["clear", id]}; {@code origin} is the page's (from the
     * host, not the page). {@code reply} gets the JSON result.
     */
    void call(String origin, JSONArray args, Consumer<String> reply) {
        String op = args.optString(0);
        switch (op) {
            case "permit":
                permit(origin, allowed -> reply.accept(value(allowed)));
                break;
            case "get":
                // A page asks only once permitted; a call without it is refused.
                if (!allowedNow(origin)) {
                    reply.accept(value(error(1, "User denied Geolocation")));
                    return;
                }
                current(args.optBoolean(1), args.optLong(2), reply);
                break;
            case "watch":
                if (!allowedNow(origin)) {
                    reply.accept(value(error(1, "User denied Geolocation")));
                    return;
                }
                mExecutor.execute(() -> watch(args.optInt(1), args.optBoolean(2),
                        args.optLong(3), reply));
                break;
            case "clear":
                mExecutor.execute(() -> clear(args.optInt(1)));
                reply.accept(value(JSONObject.NULL));
                break;
            default:
                reply.accept("{\"error\":\"unknown\"}");
        }
    }

    // --- permission -------------------------------------------------------------------

    private synchronized boolean allowedNow(String origin) {
        return origin != null && mAllowed.contains(origin) && mSettings.geolocationEnabled();
    }

    private void permit(String origin, Consumer<Boolean> answer) {
        if (origin == null || origin.isEmpty() || !mSettings.geolocationEnabled()) {
            answer.accept(false);
            return;
        }
        synchronized (this) {
            if (mAllowed.contains(origin)) {
                answer.accept(true);
                return;
            }
        }
        Boolean retained = mRetained.decision(origin);
        if (retained != null) {
            if (retained) {
                synchronized (this) {
                    mAllowed.add(origin);
                }
            }
            answer.accept(retained);
            return;
        }
        boolean first;
        synchronized (this) {
            List<Consumer<Boolean>> waiting = mAsking.get(origin);
            first = waiting == null;
            if (first) {
                waiting = new ArrayList<>();
                mAsking.put(origin, waiting);
            }
            waiting.add(answer);
        }
        if (!first) return;
        HostBridge.main().post(() -> {
            WebChromeClient chrome = mChrome.get();
            if (chrome == null || !overridesPrompt(chrome)) {
                answered(origin, false, false);
                return;
            }
            GeolocationPermissions.Callback callback =
                    (o, allow, retain) -> answered(origin, allow, retain);
            try {
                chrome.onGeolocationPermissionsShowPrompt(origin, callback);
            } catch (RuntimeException e) {
                answered(origin, false, false);
                throw e;
            }
        });
    }

    /** Whether the app's client has its own onGeolocationPermissionsShowPrompt. */
    private static boolean overridesPrompt(WebChromeClient chrome) {
        try {
            return chrome.getClass().getMethod("onGeolocationPermissionsShowPrompt",
                    String.class, GeolocationPermissions.Callback.class)
                    .getDeclaringClass() != WebChromeClient.class;
        } catch (NoSuchMethodException e) {
            return false;
        }
    }

    private void answered(String origin, boolean allow, boolean retain) {
        List<Consumer<Boolean>> waiting;
        synchronized (this) {
            waiting = mAsking.remove(origin);
            if (waiting == null) return;
            if (allow) mAllowed.add(origin);
        }
        if (retain) mRetained.retain(origin, allow);
        for (Consumer<Boolean> w : waiting) {
            w.accept(allow);
        }
    }

    /**
     * A new document: its grants, prompts and watches end, as Chromium's
     * do with the document (the app's prompt is told to hide). On the
     * JavaBridge thread, in order with the documents' calls: later, it
     * would refuse what the new document has asked already.
     */
    void documentChanged() {
        boolean asking;
        synchronized (this) {
            mAllowed.clear();
            asking = !mAsking.isEmpty();
        }
        if (asking) {
            HostBridge.main().post(() -> {
                WebChromeClient chrome = mChrome.get();
                if (chrome != null) chrome.onGeolocationPermissionsHidePrompt();
            });
            List<String> origins;
            synchronized (this) {
                origins = new ArrayList<>(mAsking.keySet());
            }
            for (String o : origins) {
                answered(o, false, false);
            }
        }
        mExecutor.execute(this::stopWatching);
    }

    /** The WebView is destroyed. */
    void destroyed() {
        documentChanged();
    }

    // --- positions --------------------------------------------------------------------

    private LocationManager manager() {
        return mContext.getSystemService(LocationManager.class);
    }

    /**
     * The request for a page's positions, from the fused provider (as
     * Chromium on Android asks a fused provider), high accuracy when the
     * page asks for it. A location chosen for the app by hand reaches the
     * page as it reaches the app's own fused requests.
     */
    private static LocationRequest request(boolean high, long interval) {
        return new LocationRequest.Builder(interval)
                .setQuality(high ? LocationRequest.QUALITY_HIGH_ACCURACY
                        : LocationRequest.QUALITY_BALANCED_POWER_ACCURACY)
                .build();
    }

    /** One position: a recent enough last known one, or the current one. */
    private void current(boolean high, long maximumAge, Consumer<String> reply) {
        LocationManager lm = manager();
        if (lm == null) {
            reply.accept(value(unavailable()));
            return;
        }
        try {
            String provider = LocationManager.FUSED_PROVIDER;
            if (maximumAge > 0) {
                Location last = lm.getLastKnownLocation(provider);
                if (last != null && ageMs(last) <= maximumAge) {
                    reply.accept(value(position(last, 0)));
                    return;
                }
            }
            lm.getCurrentLocation(provider, request(high, 0), null, mExecutor, l ->
                    reply.accept(value(l == null ? unavailable() : position(l, 0))));
        } catch (SecurityException | IllegalArgumentException e) {
            Log.w(TAG, "no position for the page: " + e.getMessage());
            reply.accept(value(unavailable()));
        }
    }

    private void watch(int id, boolean high, long after, Consumer<String> reply) {
        mWatches.add(id);
        LocationManager lm = manager();
        if (lm == null) {
            reply.accept(value(unavailable()));
            return;
        }
        if (mListener == null || (high && !mListeningHigh)) {
            if (mListener != null) lm.removeUpdates(mListener);
            LocationListener listener = this::delivered;
            try {
                lm.requestLocationUpdates(LocationManager.FUSED_PROVIDER,
                        request(high, WATCH_INTERVAL_MS), mExecutor, listener);
            } catch (SecurityException | IllegalArgumentException e) {
                Log.w(TAG, "no positions for the page: " + e.getMessage());
                mListener = null;
                reply.accept(value(unavailable()));
                return;
            }
            mListener = listener;
            mListeningHigh = high;
        }
        if (mLast != null && mSeq > after) {
            reply.accept(value(position(mLast, mSeq)));
            return;
        }
        mPolls.add(new Poll(after, reply));
        HostBridge.javaBridge().postDelayed(this::expirePolls, POLL_MS);
    }

    private void delivered(Location l) {
        mLast = l;
        mSeq++;
        String v = value(position(l, mSeq));
        List<Poll> ready = new ArrayList<>(mPolls);
        mPolls.clear();
        for (Poll p : ready) {
            p.reply.accept(v);
        }
    }

    /** Polls that waited long enough are answered empty; the page asks again. */
    private void expirePolls() {
        long now = SystemClock.uptimeMillis();
        for (Iterator<Poll> it = mPolls.iterator(); it.hasNext(); ) {
            Poll p = it.next();
            if (p.due <= now) {
                it.remove();
                p.reply.accept(value(JSONObject.NULL));
            }
        }
    }

    private void clear(int id) {
        mWatches.remove(id);
        if (mWatches.isEmpty()) stopWatching();
    }

    private void stopWatching() {
        mWatches.clear();
        if (mListener != null) {
            LocationManager lm = manager();
            if (lm != null) lm.removeUpdates(mListener);
            mListener = null;
        }
        mLast = null;
        List<Poll> ended = new ArrayList<>(mPolls);
        mPolls.clear();
        for (Poll p : ended) {
            p.reply.accept(value(JSONObject.NULL));
        }
    }

    // --- answers ----------------------------------------------------------------------

    private static long ageMs(Location l) {
        return (SystemClock.elapsedRealtimeNanos() - l.getElapsedRealtimeNanos()) / 1_000_000;
    }

    /** What the page's GeolocationPosition carries (null for what the fix has not). */
    private static JSONObject position(Location l, long seq) {
        JSONObject o = new JSONObject();
        put(o, "latitude", l.getLatitude());
        put(o, "longitude", l.getLongitude());
        put(o, "accuracy", l.hasAccuracy() ? (double) l.getAccuracy() : 0.0);
        put(o, "altitude", l.hasAltitude() ? l.getAltitude() : null);
        put(o, "altitudeAccuracy", l.hasVerticalAccuracy()
                ? (double) l.getVerticalAccuracyMeters() : null);
        put(o, "heading", l.hasBearing() && l.hasSpeed() && l.getSpeed() > 0
                ? (double) l.getBearing() : null);
        put(o, "speed", l.hasSpeed() ? (double) l.getSpeed() : null);
        put(o, "timestamp", l.getTime());
        put(o, "seq", seq);
        return o;
    }

    private static JSONObject error(int code, String message) {
        JSONObject o = new JSONObject();
        put(o, "code", code);
        put(o, "message", message);
        return o;
    }

    private static JSONObject unavailable() {
        return error(2, "Position unavailable");
    }

    private static String value(Object v) {
        JSONObject r = new JSONObject();
        put(r, "value", v);
        return r.toString();
    }

    private static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v == null ? JSONObject.NULL : v);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }
}
