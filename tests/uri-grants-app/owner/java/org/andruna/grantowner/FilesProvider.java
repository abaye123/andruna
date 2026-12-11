package org.andruna.grantowner;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.File;
import java.io.FileNotFoundException;

/** Serves files of the app's own directory, as androidx's FileProvider does. */
public class FilesProvider extends ContentProvider {
    /** The same, declared with a path that may be granted. */
    public static class Patterns extends FilesProvider {
    }

    /** The same, exported under a signature permission. */
    public static class Guarded extends FilesProvider {
    }

    private File file(Uri uri) {
        return new File(getContext().getFilesDir(), uri.getPath());
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.parseMode(mode));
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] args,
            String order) {
        MatrixCursor c = new MatrixCursor(
                new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE});
        c.addRow(new Object[] {uri.getLastPathSegment(), file(uri).length()});
        return c;
    }

    @Override
    public String getType(Uri uri) {
        return uri.getPath().endsWith(".apk") ? "application/vnd.android.package-archive"
                : "image/jpeg";
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }
}
