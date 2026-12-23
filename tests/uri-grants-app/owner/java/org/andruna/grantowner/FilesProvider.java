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
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;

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

    /** What the other app wrote into the last pipe opened for writing. */
    static final BlockingQueue<String> sReceived = new LinkedBlockingQueue<>();

    /**
     * Data made while it is read, through a pipe: "stream/N" is N bytes,
     * "broken/N" fails after them. Opened for writing, what arrives goes to
     * {@link #sReceived}.
     */
    private ParcelFileDescriptor stream(Uri uri, String mode) throws FileNotFoundException {
        int count = Integer.parseInt(uri.getLastPathSegment());
        try {
            if (mode.startsWith("w")) {
                ParcelFileDescriptor[] p = ParcelFileDescriptor.createPipe();
                new Thread(() -> {
                    try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(p[0])) {
                        sReceived.add(new String(in.readAllBytes(), StandardCharsets.UTF_8));
                    } catch (IOException e) {
                        sReceived.add(e.toString());
                    }
                }, "receive").start();
                return p[1];
            }
            if (uri.getPath().startsWith("/stream/")) {
                return openPipeHelper(uri, "text/plain", null, count,
                        (output, u, type, opts, n) -> {
                            try (OutputStream o = new FileOutputStream(
                                    output.getFileDescriptor())) {
                                o.write(text(n).getBytes(StandardCharsets.UTF_8));
                            } catch (IOException e) {
                                sReceived.add(e.toString());
                            }
                        });
            }
            ParcelFileDescriptor[] p = ParcelFileDescriptor.createReliablePipe();
            new Thread(() -> {
                try {
                    new FileOutputStream(p[1].getFileDescriptor())
                            .write(text(count).getBytes(StandardCharsets.UTF_8));
                    p[1].closeWithError("the source broke");
                } catch (IOException e) {
                    sReceived.add(e.toString());
                }
            }, "broken").start();
            return p[0];
        } catch (IOException e) {
            throw new FileNotFoundException(e.toString());
        }
    }

    static String text(int count) {
        StringBuilder b = new StringBuilder(count);
        for (int i = 0; i < count; i++) b.append((char) ('a' + i % 23));
        return b.toString();
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (uri.getPath().startsWith("/stream/") || uri.getPath().startsWith("/broken/")) {
            return stream(uri, mode);
        }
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
