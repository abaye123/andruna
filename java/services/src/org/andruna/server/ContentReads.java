package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.AttributionSource;
import android.content.IContentProvider;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteException;
import android.provider.OpenableColumns;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.function.Function;

/**
 * Reads {@code content:} addresses on behalf of an app: the APK of an
 * install intent (ADR 0211) and what an app shares with Windows (ADR 0229).
 * It also opens the address a picture taken for an app goes to (ADR 0240).
 * The caller checks the app's access before ({@link UriGrants}).
 */
final class ContentReads {
    private final UriGrants mUriGrants;
    private final Function<String, ContentProviderHolder> mProviders;

    ContentReads(UriGrants uriGrants, Function<String, ContentProviderHolder> providers) {
        mUriGrants = uriGrants;
        mProviders = providers;
    }

    /**
     * Opens {@code uri} for reading as {@code caller} would: an app's
     * provider is called by the system server, whose read the app's own
     * access was checked for; the system's providers (media, documents,
     * downloads), which answer as the caller of each call, are asked for
     * the caller's file with the caller's access. {@code missing} counts an
     * address of a system provider that cannot do that.
     */
    AssetFileDescriptor open(BrokerCodec.Caller caller, Uri uri, String missing)
            throws IOException, RemoteException {
        return open(caller, uri, "r", missing);
    }

    /** {@link #open} for writing, as {@code openOutputStream} does. */
    AssetFileDescriptor openWrite(BrokerCodec.Caller caller, Uri uri, String missing)
            throws IOException, RemoteException {
        return open(caller, uri, "w", missing);
    }

    private AssetFileDescriptor open(BrokerCodec.Caller caller, Uri uri, String mode,
            String missing) throws IOException, RemoteException {
        SystemProvider system = mUriGrants.systemProvider(uri.getAuthority());
        if (system != null) {
            ParcelFileDescriptor pfd = system.openFor(caller, uri, mode);
            return new AssetFileDescriptor(pfd, 0, AssetFileDescriptor.UNKNOWN_LENGTH);
        }
        ContentProviderHolder h = mProviders.apply(uri.getAuthority());
        if (h == null || h.provider == null || h.info == null || h.info.applicationInfo == null) {
            throw new FileNotFoundException("no provider runs for " + uri.getAuthority());
        }
        if (h.info.applicationInfo.uid < Process.FIRST_APPLICATION_UID) {
            // A system provider that cannot open for an app (none yet).
            Missing.count(caller.uid, missing);
            throw new FileNotFoundException(uri.getAuthority() + " is not opened for an app");
        }
        return h.provider.openAssetFile(self(), uri, mode, null);
    }

    /** The name and the type of {@code uri} as its provider tells them; "" or null without one. */
    String[] describe(BrokerCodec.Caller caller, Uri uri) {
        SystemProvider system = mUriGrants.systemProvider(uri.getAuthority());
        if (system != null) {
            return system.describeFor(caller, uri);
        }
        String[] out = new String[2];
        ContentProviderHolder h = mProviders.apply(uri.getAuthority());
        IContentProvider p = h != null ? h.provider : null;
        if (p == null) {
            return out;
        }
        try (Cursor c = p.query(self(), uri, new String[] {OpenableColumns.DISPLAY_NAME}, null,
                null)) {
            int i = c != null ? c.getColumnIndex(OpenableColumns.DISPLAY_NAME) : -1;
            if (i >= 0 && c.moveToFirst()) {
                out[0] = c.getString(i);
            }
        } catch (RemoteException | RuntimeException e) {
            // Many providers of one file answer no query; the address names it.
        }
        try {
            out[1] = p.getType(self(), uri);
        } catch (RemoteException | RuntimeException e) {
            // As above: the intent's type is used.
        }
        return out;
    }

    private static AttributionSource self() {
        return new AttributionSource.Builder(Process.myUid())
                .setPackageName(Packages.FRAMEWORK).build();
    }
}
