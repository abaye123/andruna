/*
 * Andruna's WebView provider (ADR 0116).
 */
package org.andruna.webkit;

import org.json.JSONException;
import org.json.JSONObject;

/** Building commands for the host. */
final class Json {
    private Json() {}

    /** Puts a field whose value JSON can hold. */
    static void put(JSONObject o, String k, Object v) {
        try {
            o.put(k, v);
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }
}
