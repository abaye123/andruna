package org.andruna.server;

import android.app.ContentProviderHolder;
import android.net.Uri;
import android.os.ParcelFileDescriptor;

import java.io.FileNotFoundException;

/**
 * A content provider the system server serves itself (the documents and
 * clipboard providers of sysd's data, the media store): its authority and
 * the holder {@code getContentProvider} returns.
 */
public interface SystemProvider {
    String authority();

    /** Every authority it answers for (a provider may have several). */
    default String[] authorities() {
        return new String[] {authority()};
    }

    ContentProviderHolder holder();

    /**
     * Whether the app {@code uid} has the access {@code modeFlags}
     * (Intent.FLAG_GRANT_READ/WRITE_URI_PERMISSION) to {@code uri} by what
     * this provider keeps itself (ADR 0196).
     */
    boolean holds(Uri uri, int uid, int modeFlags);

    /**
     * Opens {@code uri} for reading for the app {@code caller}, with the
     * access the app has itself (its own items, or what was granted to it),
     * as the app's own call would: the package installer reads the APK of
     * an install intent this way (ADR 0211). The caller's access to the
     * address was checked before.
     */
    default ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri)
            throws FileNotFoundException {
        throw new FileNotFoundException(authority() + " has no file for " + uri);
    }
}
