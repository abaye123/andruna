package org.andruna.grantclient;

import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.util.Log;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

/** What this app can reach of an address. */
final class Reach {
    private Reach() {}

    static void say(String what) {
        Log.w("GrantClient", "grant-client: " + what);
    }

    /** "name:content", or "denied". */
    static String read(Context c, Uri uri) {
        String name;
        try (Cursor q = c.getContentResolver().query(uri, null, null, null, null)) {
            name = q != null && q.moveToFirst() ? q.getString(0) : "no row";
        } catch (SecurityException e) {
            name = null;
        }
        try (InputStream in = c.getContentResolver().openInputStream(uri)) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] b = new byte[4096];
            for (int n; (n = in.read(b)) > 0; ) {
                out.write(b, 0, n);
            }
            return name + ":" + new String(out.toByteArray(), StandardCharsets.UTF_8);
        } catch (SecurityException e) {
            return name == null ? "denied" : "query allowed, file denied";
        } catch (Exception e) {
            return e.toString();
        }
    }

    static String write(Context c, Uri uri) {
        try (OutputStream out = c.getContentResolver().openOutputStream(uri, "wt")) {
            out.write("from the client".getBytes(StandardCharsets.UTF_8));
            return "written";
        } catch (SecurityException e) {
            return "denied";
        } catch (Exception e) {
            return e.toString();
        }
    }
}
