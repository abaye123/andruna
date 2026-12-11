package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;

/**
 * The notification lines the system server writes on sysd's control
 * channel (ADR 0096): plain Java with no framework types, so the host test
 * checks it against crates/andruna-sysd/tests/golden/v1-notify.txt, which
 * sysd's parser (crates/andruna-sysd/src/framework.rs) reads too.
 *
 * <pre>
 * notify &lt;package&gt; &lt;id&gt; &lt;tag&gt; &lt;channel&gt; &lt;importance&gt; &lt;activity&gt; &lt;title&gt; &lt;text&gt; [&lt;key&gt;=&lt;value&gt;]...
 * unnotify &lt;package&gt; &lt;id&gt; &lt;tag&gt;
 * toast &lt;package&gt; &lt;text&gt; &lt;duration ms&gt;
 * toast-cancel &lt;package&gt;
 * </pre>
 *
 * <p>Words are separated by one space. {@code package} is a package name,
 * {@code id} a decimal {@code int}, {@code importance} the channel's
 * importance (0 to 5, Android's {@code NotificationManager.IMPORTANCE_*}),
 * {@code activity} the content intent's activity class or {@code -}. The
 * free-text words ({@code tag}, {@code channel}, {@code title},
 * {@code text}) are their UTF-8 bytes in lower-case hex, {@code -} for an
 * empty one. The pairs after them are there only when the notification has
 * what they say ({@link Posted}'s fields); crates/andruna-sysd/src/notifications.rs
 * lists them.
 */
public final class NotificationCodec {
    /** Longest title, in UTF-8 bytes; longer ones are cut at a character. */
    public static final int MAX_TITLE = 1024;
    /** Longest text, in UTF-8 bytes. */
    public static final int MAX_TEXT = 4096;
    /** Longest tag and channel id, in UTF-8 bytes (beyond: not sent). */
    public static final int MAX_ID = 1024;
    /** Largest icon image sent; a larger one is left out. */
    public static final int MAX_ICON = 128 * 1024;
    /** Largest picture sent; a larger one is left out. */
    public static final int MAX_PICTURE = 256 * 1024;

    /** Most actions sent: Windows shows no more than five buttons. */
    public static final int MAX_ACTIONS = 5;
    /** Highest index of an action that is sent. */
    public static final int MAX_ACTION_INDEX = 255;
    /** Longest title of an action and label of its input, in UTF-8 bytes. */
    public static final int MAX_ACTION_TEXT = 256;

    private static final char[] HEX = "0123456789abcdef".toCharArray();

    private NotificationCodec() {}

    /** A button of a notification (ADR 0207). */
    public static final class Action {
        /** Its place in the app's list, which a press names. */
        public final int index;
        /**
         * Tells it from another action the app puts at the same place in an
         * update: a press for the old one must not send the new one.
         */
        public final int key;
        public final String title;
        /** The label of its text input, empty for one without; null for no input. */
        public final String reply;

        public Action(int index, String title, String reply) {
            this.index = index;
            this.title = title;
            this.reply = reply;
            this.key = 31 * title.hashCode() + (reply != null ? reply.hashCode() + 1 : 0);
        }
    }

    /** A posted notification, as sysd shows it. */
    public static final class Posted {
        public final String pkg;
        public final int id;
        public final String tag;
        public final String channel;
        public final int importance;
        public final String activity;
        public final String title;
        public final String text;
        /** The icons, from {@link #resourceIcon} or {@link #imageIcon}; null for none. */
        public String smallIcon;
        public String largeIcon;
        /** Notification.color; 0 for none. */
        public int color;
        /** What the app shows beside its name, or null. */
        public String subText;
        /** The big picture, a PNG or JPEG, or null. */
        public byte[] picture;
        /** {@link NotificationText#progress}. */
        public String progress;
        /** Whether an update does not alert again (FLAG_ONLY_ALERT_ONCE). */
        public boolean alertOnce;
        /** Its buttons, in the order they are shown. */
        public final List<Action> actions = new ArrayList<>();

        public Posted(String pkg, int id, String tag, String channel, int importance,
                String activity, String title, String text) {
            this.pkg = pkg;
            this.id = id;
            this.tag = tag;
            this.channel = channel;
            this.importance = importance;
            this.activity = activity;
            this.title = title;
            this.text = text;
        }
    }

    /** The {@code notify} line (no prefix, no newline). */
    public static String notifyLine(Posted p) {
        StringBuilder b = new StringBuilder("notify ");
        b.append(p.pkg).append(' ').append(p.id).append(' ');
        b.append(word(p.tag, MAX_ID)).append(' ');
        b.append(word(p.channel, MAX_ID)).append(' ');
        b.append(Math.max(0, Math.min(5, p.importance))).append(' ');
        b.append(isClassName(p.activity) ? p.activity : "-").append(' ');
        b.append(word(p.title, MAX_TITLE)).append(' ');
        b.append(word(p.text, MAX_TEXT));
        if (p.smallIcon != null) {
            b.append(" small=").append(p.smallIcon);
        }
        if (p.largeIcon != null) {
            b.append(" large=").append(p.largeIcon);
        }
        if (p.color != 0) {
            b.append(" color=").append(String.format(java.util.Locale.ROOT, "%08x", p.color));
        }
        if (p.subText != null && !p.subText.isEmpty()) {
            b.append(" sub=").append(word(p.subText, MAX_TITLE));
        }
        if (p.picture != null && p.picture.length > 0 && p.picture.length <= MAX_PICTURE) {
            b.append(" picture=").append(Base64.getEncoder().encodeToString(p.picture));
        }
        if (p.progress != null) {
            b.append(" progress=").append(p.progress);
        }
        if (p.alertOnce) {
            b.append(" once=1");
        }
        for (int i = 0; i < p.actions.size() && i < MAX_ACTIONS; i++) {
            Action a = p.actions.get(i);
            b.append(String.format(java.util.Locale.ROOT, " action=%d:%08x:", a.index, a.key));
            b.append(word(a.title, MAX_ACTION_TEXT));
            if (a.reply != null) {
                b.append(':').append(word(a.reply, MAX_ACTION_TEXT));
            }
        }
        return b.toString();
    }

    /** An icon that is a drawable resource of {@code pkg}, or null when it names none. */
    public static String resourceIcon(String pkg, int id) {
        return id != 0 && ("android".equals(pkg) || isPackageName(pkg))
                ? String.format(java.util.Locale.ROOT, "res:%s:%08x", pkg, id) : null;
    }

    /**
     * An icon that is an encoded image, or null for one that is missing or
     * too large; {@code adaptive} when it has an adaptive icon's margins.
     */
    public static String imageIcon(byte[] image, boolean adaptive) {
        return image != null && image.length > 0 && image.length <= MAX_ICON
                ? (adaptive ? "adaptive:" : "img:") + Base64.getEncoder().encodeToString(image)
                : null;
    }

    /** The {@code unnotify} line. */
    public static String unnotifyLine(String pkg, int id, String tag) {
        return "unnotify " + pkg + " " + id + " " + word(tag, MAX_ID);
    }

    /** The {@code toast} line of a text toast shown for {@code durationMs}. */
    public static String toastLine(String pkg, String text, int durationMs) {
        return "toast " + pkg + " " + word(text, MAX_TEXT) + " " + Math.max(0, durationMs);
    }

    /** The line that takes the text toast of {@code pkg} away before its time. */
    public static String toastCancelLine(String pkg) {
        return "toast-cancel " + pkg;
    }

    /** Whether a package name can be written as one word. */
    public static boolean isPackageName(String s) {
        if (s == null || s.isEmpty() || s.length() > 255) {
            return false;
        }
        for (String seg : s.split("\\.", -1)) {
            if (seg.isEmpty() || !Character.isLetter(seg.charAt(0)) || seg.charAt(0) > 0x7f) {
                return false;
            }
            for (int i = 1; i < seg.length(); i++) {
                char c = seg.charAt(i);
                if (c > 0x7f || !(Character.isLetterOrDigit(c) || c == '_')) {
                    return false;
                }
            }
        }
        return true;
    }

    /** A fully qualified Java class name (an activity), ASCII. */
    static boolean isClassName(String s) {
        if (s == null || s.isEmpty() || s.length() > 255) {
            return false;
        }
        for (String seg : s.split("\\.", -1)) {
            if (seg.isEmpty()) {
                return false;
            }
            char c0 = seg.charAt(0);
            if (c0 > 0x7f || !(Character.isLetter(c0) || c0 == '_' || c0 == '$')) {
                return false;
            }
            for (int i = 1; i < seg.length(); i++) {
                char c = seg.charAt(i);
                if (c > 0x7f || !(Character.isLetterOrDigit(c) || c == '_' || c == '$')) {
                    return false;
                }
            }
        }
        return true;
    }

    /** A free-text word: UTF-8 hex, cut to {@code max} bytes at a character; "-" when empty. */
    static String word(String s, int max) {
        if (s == null || s.isEmpty()) {
            return "-";
        }
        byte[] u = s.getBytes(StandardCharsets.UTF_8);
        int n = u.length;
        if (n > max) {
            n = max;
            // Do not cut inside a UTF-8 sequence.
            while (n > 0 && (u[n] & 0xc0) == 0x80) {
                n--;
            }
        }
        if (n == 0) {
            return "-";
        }
        return hex(u, n);
    }

    private static String hex(byte[] b, int n) {
        char[] out = new char[n * 2];
        for (int i = 0; i < n; i++) {
            out[2 * i] = HEX[(b[i] >> 4) & 0xf];
            out[2 * i + 1] = HEX[b[i] & 0xf];
        }
        return new String(out);
    }
}
