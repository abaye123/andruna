package org.andruna.server;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationChannelGroup;
import android.app.NotificationManager;
import android.service.notification.StatusBarNotification;
import android.util.Slog;
import android.util.Xml;

import com.android.modules.utils.TypedXmlPullParser;
import com.android.modules.utils.TypedXmlSerializer;

import org.xmlpull.v1.XmlPullParser;
import org.xmlpull.v1.XmlPullParserException;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The notification service's state of each package and its form in the
 * {@link NotificationStore}. Not synchronized: the service's lock is held.
 */
final class NotificationState {
    private static final String TAG = "AndrunaNotifications";

    /**
     * Notifications remembered per package. Windows does not say when the
     * user dismissed one, so the oldest are forgotten at some point.
     */
    private static final int MAX_SHOWN = 200;

    /** One package. */
    static final class App {
        /**
         * Its channels, with the deleted ones: as on Android, a channel
         * created again has the settings it had.
         */
        final Map<String, NotificationChannel> channels = new LinkedHashMap<>();
        final Map<String, NotificationChannelGroup> groups = new LinkedHashMap<>();
        /** Active notifications by {@link #key}. */
        final Map<String, StatusBarNotification> active = new LinkedHashMap<>();
        /**
         * Notifications Windows shows from before this system server
         * started: the app can still cancel them.
         */
        final Map<String, NotificationStore.Shown> earlier = new LinkedHashMap<>();
        /** The package that may post for it, or null. */
        String delegate;

        /** The channel {@code id}, or null without one that is not deleted. */
        NotificationChannel channel(String id) {
            NotificationChannel ch = id != null ? channels.get(id) : null;
            return ch != null && !ch.isDeleted() ? ch : null;
        }

        /** The channels that are not deleted. */
        List<NotificationChannel> channels() {
            List<NotificationChannel> out = new ArrayList<>();
            for (NotificationChannel ch : channels.values()) {
                if (!ch.isDeleted()) {
                    out.add(ch);
                }
            }
            return out;
        }

        /** {@code g} with its channels, as apps get it. */
        NotificationChannelGroup withChannels(NotificationChannelGroup g) {
            if (g == null) {
                return null;
            }
            NotificationChannelGroup out = g.clone();
            List<NotificationChannel> in = new ArrayList<>();
            for (NotificationChannel ch : channels()) {
                if (g.getId().equals(ch.getGroup())) {
                    in.add(ch);
                }
            }
            out.setChannels(in);
            return out;
        }

        /** Whether a click on one of its notifications, or a button of one, sends {@code s}. */
        boolean sends(IntentSenders.Sender s) {
            for (NotificationStore.Shown e : earlier.values()) {
                if (e.content != null && e.content.sender == s) {
                    return true;
                }
                for (NotificationStore.Press p : e.presses) {
                    if (p.intent.sender == s) {
                        return true;
                    }
                }
            }
            for (StatusBarNotification n : active.values()) {
                Notification of = n.getNotification();
                if (of.contentIntent != null && of.contentIntent.getTarget() == s) {
                    return true;
                }
                if (of.actions == null) {
                    continue;
                }
                for (Notification.Action a : of.actions) {
                    if (a.actionIntent != null && a.actionIntent.getTarget() == s) {
                        return true;
                    }
                }
            }
            return false;
        }

        void posted(StatusBarNotification sbn) {
            String key = key(sbn.getTag(), sbn.getId());
            earlier.remove(key);
            active.put(key, sbn);
            while (active.size() > MAX_SHOWN) {
                active.remove(active.keySet().iterator().next());
            }
        }

        /** The app cancels a notification; whether Windows may show it. */
        boolean cancel(String tag, int id) {
            String key = key(tag, id);
            return active.remove(key) != null | earlier.remove(key) != null;
        }

        /**
         * The app cancels its notifications of {@code channel}, or all of
         * them for null; those Windows may show.
         */
        List<NotificationStore.Shown> cancelAll(String channel) {
            List<NotificationStore.Shown> out = new ArrayList<>();
            for (NotificationStore.Shown s : shown(false)) {
                if (channel == null || channel.equals(s.channel)) {
                    out.add(s);
                    cancel(s.tag, s.id);
                }
            }
            return out;
        }

        /** Those Windows may show; {@code intents}: with what a click sends. */
        private List<NotificationStore.Shown> shown(boolean intents) {
            List<NotificationStore.Shown> out = new ArrayList<>();
            for (NotificationStore.Shown s : earlier.values()) {
                out.add(intents ? again(s) : s);
            }
            for (StatusBarNotification s : active.values()) {
                Notification n = s.getNotification();
                NotificationStore.Shown k = new NotificationStore.Shown(s.getTag(), s.getId(),
                        n.getChannelId(), (n.flags & (Notification.FLAG_ONGOING_EVENT
                                | Notification.FLAG_FOREGROUND_SERVICE)) != 0);
                // An ongoing one is taken away at the next start.
                if (intents && !k.ongoing) {
                    k.autoCancel = (n.flags & Notification.FLAG_AUTO_CANCEL) != 0;
                    k.content = n.contentIntent != null
                            ? small(IntentSenders.keep(n.contentIntent.getTarget())) : null;
                    k.presses.addAll(NotificationActions.keep(n));
                }
                out.add(k);
            }
            return out;
        }
    }

    /**
     * The largest intent kept for a click: the file is written at every
     * change, with all of them.
     */
    private static final int MAX_INTENT = 64 << 10;

    /** {@code k} if it is small enough to be kept for a notification. */
    static KeptIntent small(KeptIntent k) {
        return k != null && k.intents.length <= MAX_INTENT ? k : null;
    }

    /** {@code k} as it is now: the app may have changed or cancelled it. */
    private static KeptIntent now(KeptIntent k) {
        return k == null || k.sender == null ? k
                : small(IntentSenders.keep((IntentSenders.Sender) k.sender));
    }

    private static NotificationStore.Shown again(NotificationStore.Shown s) {
        NotificationStore.Shown out =
                new NotificationStore.Shown(s.tag, s.id, s.channel, s.ongoing);
        out.autoCancel = s.autoCancel;
        out.content = now(s.content);
        for (NotificationStore.Press p : s.presses) {
            KeptIntent intent = now(p.intent);
            if (intent != null) {
                out.presses.add(new NotificationStore.Press(p.index, p.key, p.unlocked, p.input,
                        intent));
            }
        }
        return out;
    }

    private NotificationState() {}

    static String key(String tag, int id) {
        return (tag == null ? "" : tag) + '\0' + id;
    }

    /**
     * An app creates {@code ch}, as Android's PreferencesHelper does: of a
     * channel that exists it changes the name and the description, sets a
     * group when there is none, and lowers the importance while the user
     * changed nothing. A deleted channel is there again.
     */
    static void createChannel(App app, NotificationChannel ch) {
        if (ch == null || ch.getId() == null) {
            throw new IllegalArgumentException("channel without an id");
        }
        if (ch.getGroup() != null && !app.groups.containsKey(ch.getGroup())) {
            throw new IllegalArgumentException("NotificationChannelGroup doesn't exist");
        }
        NotificationChannel old = app.channels.get(ch.getId());
        if (old == null) {
            if (ch.getImportance() < NotificationManager.IMPORTANCE_NONE
                    || ch.getImportance() > NotificationManager.IMPORTANCE_MAX) {
                throw new IllegalArgumentException("Invalid importance level");
            }
            ch.setOriginalImportance(ch.getImportance());
            app.channels.put(ch.getId(), ch);
            return;
        }
        if (old.isDeleted()) {
            old.setDeleted(false);
            old.setDeletedTimeMs(-1);
        }
        old.setName(ch.getName());
        old.setDescription(ch.getDescription());
        if (old.getGroup() == null) {
            old.setGroup(ch.getGroup());
        }
        if (old.getUserLockedFields() == 0 && ch.getImportance() < old.getImportance()) {
            old.setImportance(ch.getImportance());
        }
    }

    /** What {@code store} kept. */
    static Map<String, App> load(NotificationStore store) {
        Map<String, App> out = new HashMap<>();
        store.load().forEach((pkg, kept) -> {
            App a = new App();
            a.delegate = kept.delegate;
            for (byte[] b : kept.groups) {
                try {
                    TypedXmlPullParser p = parser(b);
                    NotificationChannelGroup g = new NotificationChannelGroup(
                            p.getAttributeValue(null, "id"), p.getAttributeValue(null, "name"));
                    g.populateFromXml(p);
                    a.groups.put(g.getId(), g);
                } catch (IOException | XmlPullParserException | RuntimeException e) {
                    Slog.w(TAG, pkg + ": a channel group is lost", e);
                }
            }
            for (byte[] b : kept.channels) {
                try {
                    TypedXmlPullParser p = parser(b);
                    NotificationChannel ch = new NotificationChannel(
                            p.getAttributeValue(null, "id"), p.getAttributeValue(null, "name"),
                            p.getAttributeInt(null, "importance",
                                    NotificationManager.IMPORTANCE_UNSPECIFIED));
                    ch.populateFromXml(p);
                    a.channels.put(ch.getId(), ch);
                } catch (IOException | XmlPullParserException | RuntimeException e) {
                    Slog.w(TAG, pkg + ": a channel is lost", e);
                }
            }
            for (NotificationStore.Shown s : kept.shown) {
                a.earlier.put(key(s.tag, s.id), s);
            }
            out.put(pkg, a);
        });
        return out;
    }

    /** {@code apps} as the store keeps them. */
    static Map<String, NotificationStore.App> keep(Map<String, App> apps) {
        Map<String, NotificationStore.App> out = new LinkedHashMap<>();
        apps.forEach((pkg, a) -> {
            NotificationStore.App k = new NotificationStore.App();
            k.delegate = a.delegate;
            try {
                for (NotificationChannelGroup g : a.groups.values()) {
                    k.groups.add(xml(g::writeXml));
                }
                for (NotificationChannel ch : a.channels.values()) {
                    k.channels.add(xml(ch::writeXml));
                }
            } catch (IOException e) {
                // In memory: cannot happen.
                throw new IllegalStateException(e);
            }
            List<NotificationStore.Shown> shown = a.shown(true);
            k.shown.addAll(shown.subList(Math.max(0, shown.size() - MAX_SHOWN), shown.size()));
            NotificationStore.limit(k.shown);
            out.put(pkg, k);
        });
        return out;
    }

    private interface Writer {
        void write(TypedXmlSerializer out) throws IOException;
    }

    private static byte[] xml(Writer w) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        TypedXmlSerializer out = Xml.newFastSerializer();
        out.setOutput(bytes, "UTF-8");
        out.startDocument(null, true);
        w.write(out);
        out.endDocument();
        return bytes.toByteArray();
    }

    private static TypedXmlPullParser parser(byte[] xml)
            throws IOException, XmlPullParserException {
        TypedXmlPullParser p = Xml.newFastPullParser();
        p.setInput(new ByteArrayInputStream(xml), "UTF-8");
        int type;
        while ((type = p.next()) != XmlPullParser.START_TAG) {
            if (type == XmlPullParser.END_DOCUMENT) {
                throw new XmlPullParserException("no element");
            }
        }
        return p;
    }
}
