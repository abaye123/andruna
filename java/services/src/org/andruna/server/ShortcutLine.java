package org.andruna.server;

import java.nio.charset.StandardCharsets;

/**
 * The {@code shortcuts} line: what an app shows in its jump list now
 * (ADR 0251, crates/andruna-sysd/src/shortcuts.rs).
 *
 * <pre>
 * shortcuts &lt;package&gt; [&lt;id hex&gt;:&lt;label hex&gt;:&lt;icon&gt;]...
 * </pre>
 *
 * An icon is as in {@link NotificationCodec}, {@code -} for the app's, or
 * {@link #KEPT}. Pure Java: a host test reads it.
 */
public final class ShortcutLine {
    /** Most shortcuts shown (shortcuts::MAX_SHOWN). */
    public static final int MAX_SHOWN = 10;
    /** Longest id in bytes (shortcuts::MAX_ID); one that is longer is not shown. */
    public static final int MAX_ID = 300;
    /** Longest label in bytes; it is cut. */
    private static final int MAX_LABEL = 256;

    /** The icon sysd drew for this shortcut before. */
    public static final String KEPT = "kept";

    private final StringBuilder mLine;
    private int mCount;

    public ShortcutLine(String pkg) {
        mLine = new StringBuilder("shortcuts ").append(pkg);
    }

    /** Whether no more can be added. */
    public boolean full() {
        return mCount >= MAX_SHOWN;
    }

    /** Adds a shortcut unless it cannot be shown; {@code icon} is null for the app's. */
    public void add(String id, String label, String icon) {
        if (full() || id == null || id.isEmpty() || label == null || label.trim().isEmpty()
                || id.getBytes(StandardCharsets.UTF_8).length > MAX_ID) {
            return;
        }
        mLine.append(' ').append(NotificationCodec.word(id, MAX_ID)).append(':')
                .append(NotificationCodec.word(label, MAX_LABEL)).append(':')
                .append(icon != null ? icon : "-");
        mCount++;
    }

    @Override
    public String toString() {
        return mLine.toString();
    }
}
