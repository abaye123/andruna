package org.andruna.server;

/**
 * What a Windows notification says for an Android one. Windows shows the
 * first lines and the rest when the user expands it, as Android does with
 * a big text, so the longest form of the text is the one sent. Plain Java,
 * so the host test runs it.
 */
final class NotificationText {
    private NotificationText() {}

    /**
     * The text: the big text, else an inbox's lines, else the content text,
     * else the ticker. {@code ticker} is null when the notification has a
     * title to show.
     */
    static String body(CharSequence text, CharSequence bigText, CharSequence[] lines,
            CharSequence ticker) {
        if (bigText != null && bigText.length() > 0) {
            return bigText.toString();
        }
        StringBuilder all = new StringBuilder();
        if (lines != null) {
            for (CharSequence l : lines) {
                if (l != null && l.length() > 0) {
                    all.append(all.length() > 0 ? "\n" : "").append(l);
                }
            }
        }
        if (all.length() > 0) {
            return all.toString();
        }
        if (text != null && text.length() > 0) {
            return text.toString();
        }
        return ticker != null ? ticker.toString() : "";
    }

    /**
     * The progress of {@code setProgress(max, progress, indeterminate)} as
     * the line's value: thousandths, {@code busy}, or null for none.
     */
    static String progress(int progress, int max, boolean indeterminate) {
        if (indeterminate) {
            return "busy";
        }
        if (max <= 0) {
            return null;
        }
        return Long.toString(1000L * Math.max(0, Math.min(progress, max)) / max);
    }
}
