/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import org.json.JSONException;
import org.json.JSONObject;

/** Building commands for the host. */
final class Json {
    private Json() {}

    /** A string as JSON text; unpaired surrogates, which UTF-8 cannot hold,
     *  are escaped. */
    static String text(String s) {
        String q = JSONObject.quote(s);
        StringBuilder b = null;
        for (int i = 0; i < q.length(); i++) {
            char c = q.charAt(i);
            if (Character.isHighSurrogate(c) && i + 1 < q.length()
                    && Character.isLowSurrogate(q.charAt(i + 1))) {
                if (b != null) b.append(c).append(q.charAt(i + 1));
                i++;
            } else if (Character.isSurrogate(c)) {
                if (b == null) b = new StringBuilder(q).delete(i, q.length());
                b.append(String.format(java.util.Locale.ROOT, "\\u%04x", (int) c));
            } else if (b != null) {
                b.append(c);
            }
        }
        return b == null ? q : b.toString();
    }

    /** The string of a JSON text. */
    static String parse(String json) {
        try {
            return new org.json.JSONArray("[" + json + "]").getString(0);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }

    /** Puts a field whose value JSON can hold. */
    static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }
}
