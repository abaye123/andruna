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

    /** A process of the app {@code uid} ended. */
    default void appEnded(int uid) {
    }

    /**
     * Opens {@code uri} for the app {@code caller} in {@code mode} ("r",
     * or "w" for a picture taken for the app, ADR 0240), with the
     * access the app has itself (its own items, or what was granted to it),
     * as the app's own call would: the package installer reads the APK of
     * an install intent this way (ADR 0211). The caller's access to the
     * address was checked before.
     */
    default ParcelFileDescriptor openFor(BrokerCodec.Caller caller, Uri uri, String mode)
            throws FileNotFoundException {
        throw new FileNotFoundException(authority() + " has no file for " + uri);
    }

    /**
     * The display name and the MIME type of {@code uri}, which the app
     * {@code caller} shares with Windows (ADR 0229); null for what is not
     * known. The caller's access was checked before.
     */
    default String[] describeFor(BrokerCodec.Caller caller, Uri uri) {
        return new String[2];
    }
}
