package org.andruna.other;

import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Bundle;

import java.io.IOException;
import java.io.InputStream;

/** Takes a word or an image another app shares, and reports it. */
public final class ShareActivity extends AnswerActivity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Uri stream = getIntent().getParcelableExtra(Intent.EXTRA_STREAM, Uri.class);
        report(stream == null ? "text " + getIntent().getStringExtra(Intent.EXTRA_TEXT)
                : "image " + image(stream));
    }

    private String image(Uri uri) {
        try (InputStream in = getContentResolver().openInputStream(uri)) {
            Bitmap b = BitmapFactory.decodeStream(in);
            return b == null ? "broken" : b.getWidth() + "x" + b.getHeight();
        } catch (SecurityException e) {
            return "denied";
        } catch (IOException e) {
            return "failed " + e;
        }
    }
}
