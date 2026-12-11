package org.andruna.tasks;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.net.Uri;
import android.os.ParcelFileDescriptor;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;

/**
 * Notes other apps read only with a grant: {@code /lunch} is the text
 * "lunch of tasks", {@code /picture.png} an image of 6 by 4 pixels.
 */
public final class NotesProvider extends ContentProvider {
    static Uri note(String name) {
        return Uri.parse("content://org.andruna.tasks.notes/" + name);
    }

    /** The text behind {@code uri}, or "denied". */
    static String read(Context context, Uri uri) {
        if (uri == null) {
            return "nothing";
        }
        try (InputStream in = context.getContentResolver().openInputStream(uri)) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8);
        } catch (SecurityException e) {
            return "denied";
        } catch (IOException e) {
            return "failed " + e;
        }
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        String name = uri.getLastPathSegment();
        File f = new File(getContext().getFilesDir(), name + ".txt");
        try {
            if (name.endsWith(".png")) {
                try (OutputStream out = Files.newOutputStream(f.toPath())) {
                    Bitmap.createBitmap(6, 4, Bitmap.Config.ARGB_8888)
                            .compress(Bitmap.CompressFormat.PNG, 100, out);
                }
            } else {
                Files.write(f.toPath(), (name + " of tasks").getBytes(StandardCharsets.UTF_8));
            }
        } catch (IOException e) {
            throw new FileNotFoundException(e.toString());
        }
        return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public String getType(Uri uri) {
        return uri.getPath().endsWith(".png") ? "image/png" : "text/plain";
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] args,
            String order) {
        return null;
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
