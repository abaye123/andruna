package org.andruna.clipfiles;

import android.app.Activity;
import android.app.admin.DevicePolicyManager;
import android.app.role.RoleManager;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ComponentName;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.provider.ContactsContract;
import android.provider.MediaStore;
import android.util.Log;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/**
 * The clipboard and the file picker from an app (ADR 0073, ADR 0074): in
 * onCreate it copies Hebrew text with ClipboardManager and pastes it back,
 * then asks for a text document with ACTION_OPEN_DOCUMENT. The picker's
 * result arrives in onActivityResult; the document is read through the
 * ContentResolver. Then it asks for several documents (EXTRA_ALLOW_MULTIPLE),
 * for pictures with the photo picker and as from a gallery, for a role (RoleManager) and to become a device administrator, reports
 * each result, and finishes. Each step is a warning in the
 * log (sysd logs it with the host's standard error), starting with
 * "clipfiles: ".
 *
 * <p>The activity shows no window (Theme.NoDisplay). It targets API 22, so
 * it may stay unfinished after onResume while it waits for the picker.
 */
public class MainActivity extends Activity {
    private static final String TAG = "ClipFiles";
    static final String HEBREW = "שלום, עולם";
    private static final int PICK = 7;
    private static final int PICK_MANY = 8;
    private static final int ROLE = 9;
    private static final int ADMIN = 10;
    private static final int PHOTO = 11;
    private static final int PHOTOS = 12;
    private static final int GALLERY = 13;
    private static final int TOO_MANY = 14;

    private static void say(String s) {
        System.out.println("clipfiles: " + s);
        System.out.flush();
        // Warnings reach the host's standard error, which sysd logs (an app's
        // System.out goes to the log, where information lines stay).
        Log.w(TAG, "clipfiles: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            ClipboardManager cm = getSystemService(ClipboardManager.class);
            cm.setPrimaryClip(ClipData.newPlainText("andruna", HEBREW));
            say("clip set");
            ClipData c = cm.getPrimaryClip();
            CharSequence text = c != null && c.getItemCount() > 0 ? c.getItemAt(0).getText() : null;
            say("clip got " + (text != null ? text : "null"));
            say("clip has " + cm.hasPrimaryClip());
        } catch (RuntimeException e) {
            say("clip failed " + e);
        }
        Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType("text/plain");
        try {
            startActivityForResult(pick, PICK);
            say("picker started");
        } catch (RuntimeException e) {
            say("picker failed " + e);
            finish();
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        say("onResume");
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode == PICK) {
            Uri uri = data != null ? data.getData() : null;
            say("picker result " + requestCode + " " + resultCode + " "
                    + (uri != null ? uri : "-"));
            if (resultCode == RESULT_OK && uri != null) {
                say("document " + read(uri));
            }
            // Several documents: the result has them as ClipData only, as
            // DocumentsUI answers.
            next(PICK_MANY, new Intent(Intent.ACTION_OPEN_DOCUMENT)
                    .addCategory(Intent.CATEGORY_OPENABLE)
                    .setType("text/plain")
                    .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true));
        } else if (requestCode == PICK_MANY) {
            ClipData clip = data != null ? data.getClipData() : null;
            StringBuilder docs = new StringBuilder();
            for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
                docs.append(' ').append(read(clip.getItemAt(i).getUri()));
            }
            say("many result " + resultCode + " data "
                    + (data != null && data.getData() != null ? "set" : "-") + " clip "
                    + (clip != null ? clip.getItemCount() : 0) + docs);
            // An app asks first whether anything picks.
            Intent photo = new Intent(MediaStore.ACTION_PICK_IMAGES);
            say("resolves " + (new Intent(Intent.ACTION_GET_CONTENT).setType("image/*")
                    .resolveActivity(getPackageManager()) != null)
                    + " " + (photo.resolveActivity(getPackageManager()) != null)
                    + " " + getPackageManager().queryIntentActivities(photo, 0).size()
                    + " contacts " + (new Intent(Intent.ACTION_PICK,
                            ContactsContract.Contacts.CONTENT_URI)
                                    .resolveActivity(getPackageManager()) != null));
            next(PHOTO, photo);
        } else if (requestCode == PHOTO) {
            say("photo result " + resultCode + " " + picture(data));
            next(PHOTOS, new Intent(MediaStore.ACTION_PICK_IMAGES).setType("image/*")
                    .putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, 2));
        } else if (requestCode == PHOTOS) {
            // Three were chosen, two is what the app takes.
            say("photos result " + resultCode + " " + picture(data));
            next(GALLERY, new Intent(Intent.ACTION_PICK,
                    MediaStore.Images.Media.EXTERNAL_CONTENT_URI));
        } else if (requestCode == GALLERY) {
            say("gallery result " + resultCode + " " + picture(data));
            // Out of the photo picker's range: canceled without a dialog.
            next(TOO_MANY, new Intent(MediaStore.ACTION_PICK_IMAGES)
                    .putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, 1));
        } else if (requestCode == TOO_MANY) {
            say("limit result " + resultCode);
            // A role, which no device here offers: declined without a screen.
            next(ROLE, getSystemService(RoleManager.class)
                    .createRequestRoleIntent(RoleManager.ROLE_BROWSER));
        } else if (requestCode == ROLE) {
            say("role result " + resultCode);
            next(ADMIN, new Intent(DevicePolicyManager.ACTION_ADD_DEVICE_ADMIN)
                    .putExtra(DevicePolicyManager.EXTRA_DEVICE_ADMIN,
                            new ComponentName(this, MainActivity.class)));
        } else {
            say("admin result " + resultCode);
            finish();
        }
    }

    private void next(int request, Intent intent) {
        try {
            startActivityForResult(intent, request);
        } catch (RuntimeException e) {
            say("request " + request + " failed " + e);
            finish();
        }
    }

    /** What a result with pictures has, and whether the first can be written. */
    private String picture(Intent data) {
        if (data == null || data.getClipData() == null) {
            return "none";
        }
        ClipData clip = data.getClipData();
        Uri first = clip.getItemAt(0).getUri();
        String write;
        try (java.io.OutputStream out = getContentResolver().openOutputStream(first)) {
            write = "written";
        } catch (Exception e) {
            write = "read-only";
        }
        return "data " + first.equals(data.getData()) + " clip " + clip.getItemCount() + " "
                + getContentResolver().getType(first) + " " + read(first) + " " + write;
    }

    private String read(Uri uri) {
        try (InputStream in = getContentResolver().openInputStream(uri)) {
            ByteArrayOutputStream b = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) > 0) {
                b.write(buf, 0, n);
            }
            return new String(b.toByteArray(), StandardCharsets.UTF_8);
        } catch (Exception e) {
            return "failed " + e;
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        say("onDestroy");
    }
}
