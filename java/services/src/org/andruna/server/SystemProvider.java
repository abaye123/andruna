package org.andruna.server;

import android.app.ContentProviderHolder;
import android.net.Uri;

/**
 * A content provider the system server serves itself (the documents and
 * clipboard providers of sysd's data, the media store): its authority and
 * the holder {@code getContentProvider} returns.
 */
public interface SystemProvider {
    String authority();

    ContentProviderHolder holder();

    /**
     * Whether the app {@code uid} has the access {@code modeFlags}
     * (Intent.FLAG_GRANT_READ/WRITE_URI_PERMISSION) to {@code uri} by what
     * this provider keeps itself (ADR 0196).
     */
    boolean holds(Uri uri, int uid, int modeFlags);
}
