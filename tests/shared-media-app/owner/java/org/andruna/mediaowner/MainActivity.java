package org.andruna.mediaowner;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.graphics.Bitmap;
import android.net.Uri;
import android.os.Bundle;
import android.provider.MediaStore;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;

/**
 * Has three files in shared storage: a picture through the media store, one
 * written by its path (which nobody tells the store of), and a text among
 * its downloads.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                make();
                Log.w("test", "media-owner: done");
            } catch (Exception e) {
                Log.w("test", "media-owner: FAILED " + e);
            }
        }, "media").start();
    }

    private void make() throws Exception {
        ContentResolver r = getContentResolver();
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, "pic.jpg");
        v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
        v.put(MediaStore.MediaColumns.RELATIVE_PATH, "Pictures/Trip");
        Uri pic = r.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
        try (OutputStream o = r.openOutputStream(pic)) {
            picture(o);
        }
        File dir = new File("/sdcard/DCIM/Camera");
        dir.mkdirs();
        try (OutputStream o = new FileOutputStream(new File(dir, "cam.jpg"))) {
            picture(o);
        }
        try (OutputStream o = new FileOutputStream("/sdcard/Download/plan.txt")) {
            o.write("plan".getBytes());
        }
    }

    private static void picture(OutputStream o) {
        Bitmap.createBitmap(40, 30, Bitmap.Config.ARGB_8888)
                .compress(Bitmap.CompressFormat.JPEG, 90, o);
    }
}
