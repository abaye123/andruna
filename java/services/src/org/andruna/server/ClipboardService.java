package org.andruna.server;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.IClipboard;
import android.content.IOnPrimaryClipChangedListener;
import android.net.Uri;
import android.os.Parcel;
import android.os.PersistableBundle;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIClipboard;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * {@code clipboard}: the Windows clipboard, through sysd (ADR 0073). Each
 * call is forwarded on the broker channel ({@link Broker}) with the
 * calling app's uid and package; sysd applies the focus rule (only the
 * app whose window has the focus reads) and the formats. A clip sysd
 * cannot give (the app has no focus, the session is locked, sysd is not
 * reachable) reads as an empty clipboard, as Android answers an app that
 * may not read it.
 *
 * <p>Implemented: setPrimaryClip, setPrimaryClipAsPackage (the package's
 * own clip: the source is the caller), clearPrimaryClip, getPrimaryClip,
 * getPrimaryClipDescription, hasPrimaryClip, hasClipboardText,
 * addPrimaryClipChangedListener, removePrimaryClipChangedListener,
 * getPrimaryClipSource (null: the source is not given to apps),
 * areClipboardAccessNotificationsEnabledForUser (false: no "pasted from"
 * notice yet). Other methods: Android's unsupported path.
 *
 * <p>An item whose URI names an image of another app is sent as its URI
 * (and its text); reading the image as the app is not done yet. The app
 * that reads a clip is granted its addresses until the next one ({@link
 * UriGrants#clipRead}, ADR 0196).
 */
public final class ClipboardService extends UnsupportedIClipboard {
    public static final String NAME = "clipboard";
    private static final String TAG = "AndrunaClipboard";
    /** How long a first call waits for sysd's broker line. */
    private static final long CONNECT_WAIT_MS = 5_000;

    private final Control mControl;
    private final UriGrants mUriGrants;
    private final Coverage mCoverage;
    /** Change listeners by package (sysd names the packages to call). */
    private final Map<String, RemoteCallbackList<IOnPrimaryClipChangedListener>> mListeners =
            new HashMap<>();
    private Broker mNoticeSource;

    public ClipboardService(Control control, UriGrants uriGrants) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mUriGrants = uriGrants;
        mCoverage = new Coverage(NAME, getClass(), IClipboard.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    private final java.util.function.Consumer<BrokerCodec.Message> mNoticeListener =
            this::onNotice;

    private Broker broker() {
        Broker b = Broker.get(CONNECT_WAIT_MS);
        if (b != null) {
            synchronized (this) {
                if (mNoticeSource != b) {
                    mNoticeSource = b;
                    b.addNoticeListener(mNoticeListener);
                }
            }
        }
        return b;
    }

    /** One call to sysd; null when sysd cannot be asked. */
    private BrokerCodec.Message ask(BrokerCodec.Message call) {
        Broker b = broker();
        if (b == null) {
            Slog.w(TAG, "no broker channel: the clipboard is empty");
            return null;
        }
        try {
            return b.call(call, Broker.CALL_TIMEOUT_MS);
        } catch (IOException | SecurityException e) {
            // Windows refuses the clipboard while the session is locked, and
            // a read without the focus is denied: an empty clipboard to the
            // app, as Android answers.
            Slog.w(TAG, "clipboard call 0x" + Integer.toHexString(call.kind) + " failed: "
                    + e.getMessage());
            return null;
        }
    }

    // --- conversions ----------------------------------------------------------

    /** The broker's clip for an app's {@code ClipData}. */
    static BrokerCodec.Clip toBroker(ClipData data) {
        BrokerCodec.Clip c = new BrokerCodec.Clip();
        ClipDescription d = data.getDescription();
        if (d != null) {
            c.label = d.getLabel() != null ? d.getLabel().toString() : "";
            for (int i = 0; i < d.getMimeTypeCount(); i++) {
                c.mimeTypes.add(d.getMimeType(i));
            }
            PersistableBundle extras = d.getExtras();
            c.sensitive = extras != null
                    && extras.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false);
        }
        for (int i = 0; i < data.getItemCount(); i++) {
            ClipData.Item it = data.getItemAt(i);
            BrokerCodec.ClipItem bi = new BrokerCodec.ClipItem();
            CharSequence text = it.getText();
            bi.text = text != null ? text.toString() : null;
            bi.html = it.getHtmlText();
            bi.uri = it.getUri() != null ? it.getUri().toString() : null;
            if (bi.text == null && bi.html == null && bi.uri == null && it.getIntent() != null) {
                // An intent item: its URI form, as Item.coerceToText gives.
                bi.text = it.getIntent().toUri(android.content.Intent.URI_INTENT_SCHEME);
            }
            c.items.add(bi);
        }
        return c;
    }

    /** The app's {@code ClipData} for a clip sysd returned. */
    static ClipData fromBroker(BrokerCodec.Clip c, boolean withItems) {
        ClipDescription d = description(c);
        ArrayList<ClipData.Item> items = new ArrayList<>();
        if (withItems) {
            for (BrokerCodec.ClipItem i : c.items) {
                items.add(new ClipData.Item(i.text, i.html, null,
                        i.uri != null ? Uri.parse(i.uri) : null));
            }
        }
        if (items.isEmpty()) {
            // ClipData needs one item.
            items.add(new ClipData.Item((CharSequence) ""));
        }
        return new ClipData(d, items);
    }

    static ClipDescription description(BrokerCodec.Clip c) {
        String[] types = c.mimeTypes.isEmpty()
                ? new String[] {ClipDescription.MIMETYPE_TEXT_PLAIN}
                : c.mimeTypes.toArray(new String[0]);
        ClipDescription d = new ClipDescription(c.label, types);
        d.setTimestamp(c.timestampMs);
        if (c.sensitive) {
            PersistableBundle extras = new PersistableBundle();
            extras.putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true);
            d.setExtras(extras);
        }
        return d;
    }

    // --- IClipboard -----------------------------------------------------------

    @Override
    public void setPrimaryClip(ClipData clip, String callingPackage, String attributionTag,
            int userId, int deviceId) {
        if (clip == null) {
            throw new NullPointerException("clip");
        }
        if (clip.getItemCount() == 0) {
            throw new IllegalArgumentException("No items");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.CLIP_SET,
                Broker.caller(mControl, callingPackage));
        m.clip = toBroker(clip);
        mUriGrants.clipSet(android.os.Binder.getCallingUid(), clip);
        ask(m);
    }

    @Override
    public void setPrimaryClipAsPackage(ClipData clip, String callingPackage,
            String attributionTag, int userId, int deviceId, String sourcePackage) {
        // Android lets only a holder of SET_CLIP_SOURCE name another source;
        // no app holds it, and sysd records the caller as the source.
        setPrimaryClip(clip, callingPackage, attributionTag, userId, deviceId);
    }

    @Override
    public void clearPrimaryClip(String callingPackage, String attributionTag, int userId,
            int deviceId) {
        ask(BrokerCodec.call(BrokerCodec.CLIP_CLEAR, Broker.caller(mControl, callingPackage)));
        mUriGrants.clipSet(android.os.Binder.getCallingUid(), null);
    }

    @Override
    public ClipData getPrimaryClip(String pkg, String attributionTag, int userId, int deviceId) {
        BrokerCodec.Caller caller = Broker.caller(mControl, pkg);
        BrokerCodec.Message r = ask(BrokerCodec.call(BrokerCodec.CLIP_GET, caller));
        if (r == null || r.kind != BrokerCodec.CLIP || r.clip == null) {
            return null;
        }
        ClipData clip = fromBroker(r.clip, true);
        mUriGrants.clipRead(caller.uid, caller.packageName, clip);
        return clip;
    }

    @Override
    public ClipDescription getPrimaryClipDescription(String callingPackage,
            String attributionTag, int userId, int deviceId) {
        BrokerCodec.Message r = ask(BrokerCodec.call(BrokerCodec.CLIP_DESCRIPTION,
                Broker.caller(mControl, callingPackage)));
        if (r == null || r.kind != BrokerCodec.CLIP || r.clip == null) {
            return null;
        }
        return description(r.clip);
    }

    private BrokerCodec.Message has(String callingPackage) {
        BrokerCodec.Message r = ask(BrokerCodec.call(BrokerCodec.CLIP_HAS,
                Broker.caller(mControl, callingPackage)));
        return r != null && r.kind == BrokerCodec.HAS ? r : null;
    }

    @Override
    public boolean hasPrimaryClip(String callingPackage, String attributionTag, int userId,
            int deviceId) {
        BrokerCodec.Message r = has(callingPackage);
        return r != null && r.hasClip;
    }

    @Override
    public boolean hasClipboardText(String callingPackage, String attributionTag, int userId,
            int deviceId) {
        BrokerCodec.Message r = has(callingPackage);
        return r != null && r.hasText;
    }

    @Override
    public String getPrimaryClipSource(String callingPackage, String attributionTag,
            int userId, int deviceId) {
        // Android gives the source only to holders of SET_CLIP_SOURCE.
        Broker.caller(mControl, callingPackage);
        return null;
    }

    @Override
    public boolean areClipboardAccessNotificationsEnabledForUser(int userId) {
        return false;
    }

    @Override
    public void addPrimaryClipChangedListener(IOnPrimaryClipChangedListener listener,
            String callingPackage, String attributionTag, int userId, int deviceId) {
        BrokerCodec.Caller c = Broker.caller(mControl, callingPackage);
        boolean first;
        synchronized (mListeners) {
            RemoteCallbackList<IOnPrimaryClipChangedListener> l = mListeners.get(c.packageName);
            if (l == null) {
                l = new RemoteCallbackList<>();
                mListeners.put(c.packageName, l);
            }
            first = l.getRegisteredCallbackCount() == 0;
            l.register(listener);
        }
        if (first) {
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.CLIP_WATCH, c);
            m.flag = true;
            ask(m);
        }
    }

    @Override
    public void removePrimaryClipChangedListener(IOnPrimaryClipChangedListener listener,
            String callingPackage, String attributionTag, int userId, int deviceId) {
        BrokerCodec.Caller c = Broker.caller(mControl, callingPackage);
        boolean last = false;
        synchronized (mListeners) {
            RemoteCallbackList<IOnPrimaryClipChangedListener> l = mListeners.get(c.packageName);
            if (l != null) {
                l.unregister(listener);
                last = l.getRegisteredCallbackCount() == 0;
            }
        }
        if (last) {
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.CLIP_WATCH, c);
            m.flag = false;
            ask(m);
        }
    }

    /** sysd's ClipChanged: the packages that may read the new clip now. */
    void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.CLIP_CHANGED) {
            return;
        }
        for (BrokerCodec.Caller c : m.callers) {
            RemoteCallbackList<IOnPrimaryClipChangedListener> l;
            synchronized (mListeners) {
                l = mListeners.get(c.packageName);
            }
            if (l == null) {
                continue;
            }
            synchronized (l) {
                int n = l.beginBroadcast();
                try {
                    for (int i = 0; i < n; i++) {
                        try {
                            l.getBroadcastItem(i).dispatchPrimaryClipChanged();
                        } catch (RemoteException e) {
                            // The app died; RemoteCallbackList drops it.
                        }
                    }
                } finally {
                    l.finishBroadcast();
                }
            }
        }
    }

    /** The packages with listeners (tests). */
    List<String> watchers() {
        synchronized (mListeners) {
            return new ArrayList<>(Arrays.asList(mListeners.keySet().toArray(new String[0])));
        }
    }
}
