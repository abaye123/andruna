package org.andruna.server;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;

/**
 * What of a share intent Windows' share sheet takes (ADR 0229), without the
 * framework so that the host tests run it ({@link WindowsShare} reads the
 * intent).
 */
final class ShareRules {
    /** As sysd's limit (crates/andruna-sysd/src/share). */
    static final int MAX_FILES = 100;

    private ShareRules() {}

    /** Whether {@code action} shares something. */
    static boolean shares(String action) {
        return "android.intent.action.SEND".equals(action)
                || "android.intent.action.SEND_MULTIPLE".equals(action);
    }

    /** {@code texts} as one text: one per line, empty ones left out. */
    static String text(List<? extends CharSequence> texts) {
        StringBuilder b = new StringBuilder();
        for (CharSequence t : texts) {
            if (t == null || t.length() == 0) {
                continue;
            }
            if (b.length() > 0) {
                b.append('\n');
            }
            b.append(t);
        }
        return b.toString();
    }

    /**
     * The addresses to share, each once and in order; null when one is not a
     * {@code content:} address or there are too many: then nothing is
     * shared, rather than a part of it without a word.
     */
    static List<String> streams(List<String> uris) {
        LinkedHashSet<String> out = new LinkedHashSet<>();
        for (String u : uris) {
            if (u == null) {
                continue;
            }
            if (!u.regionMatches(true, 0, "content://", 0, 10)) {
                return null;
            }
            out.add(u);
        }
        return out.size() > MAX_FILES ? null : new ArrayList<>(out);
    }

    /**
     * The MIME type of one shared file: what its provider says, else the
     * intent's when that names one type, else "".
     */
    static String type(String provider, String intent) {
        for (String t : new String[] {provider, intent}) {
            if (t != null && t.indexOf('/') > 0 && t.indexOf('*') < 0) {
                return t;
            }
        }
        return "";
    }

    /** Waits until the source of a copy has something to read, or ends. */
    interface Source {
        /** False when it gave nothing for too long. */
        boolean ready() throws IOException;
    }

    /**
     * Copies {@code in}, which may never end, to {@code out}: false when it
     * has more than {@code most} bytes, which are written then. A source that
     * gives nothing ends it: sysd keeps room for the file until then.
     */
    static boolean copy(InputStream in, Source source, OutputStream out, long most)
            throws IOException {
        byte[] b = new byte[64 * 1024];
        long left = most;
        int n;
        while (true) {
            if (!source.ready()) {
                throw new IOException("the provider of a shared file gives nothing");
            }
            n = in.read(b);
            if (n < 0) {
                return true;
            }
            out.write(b, 0, (int) Math.min(n, left));
            if (n > left) {
                return false;
            }
            left -= n;
        }
    }

    /** The display name of one shared file: the provider's, else the address's last part. */
    static String name(String provider, String lastSegment) {
        if (provider != null && !provider.isBlank()) {
            return provider;
        }
        if (lastSegment == null) {
            return "";
        }
        return lastSegment.substring(lastSegment.lastIndexOf('/') + 1);
    }
}
