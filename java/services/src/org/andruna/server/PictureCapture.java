package org.andruna.server;

import android.Manifest;
import android.app.ContentProviderHolder;
import android.content.ComponentName;
import android.content.ContentProvider;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.res.AssetFileDescriptor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;
import android.provider.MediaStore;
import android.system.ErrnoException;
import android.system.Os;
import android.util.Slog;

import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.function.Consumer;
import java.util.function.Function;

/**
 * The camera app's side of {@code MediaStore.ACTION_IMAGE_CAPTURE} (ADR
 * 0240). sysd shows the manager's camera window and hands back the picture;
 * it is written here to the address the app gave ({@code EXTRA_OUTPUT}),
 * with the access the app has to it, or returned small in the result, as
 * Android's camera app does. The app needs no camera permission for this
 * and gets nothing but the picture.
 */
final class PictureCapture {
    private static final String TAG = "AndrunaPicture";

    /** As sysd's {@code chooser::CAMERA}: it names the target for the user. */
    static final String ACTIVITY = "com.android.camera.CameraActivity";
    /** The most pixels of a picture returned in the result, as the camera app's. */
    static final int THUMBNAIL_PIXELS = 50 * 1024;

    private final Packages mPackages;
    private final UriGrants mUriGrants;
    private final ContentReads mContent;

    PictureCapture(Packages packages, UriGrants uriGrants,
            Function<String, ContentProviderHolder> providers) {
        mPackages = packages;
        mUriGrants = uriGrants;
        mContent = new ContentReads(uriGrants, providers);
    }

    static ComponentName component() {
        return new ComponentName(Packages.FRAMEWORK, ACTIVITY);
    }

    /**
     * Whether {@code intent} asks the camera app for a picture, and there is
     * a camera (or an image in place of one, ADR 0175) to take it with.
     */
    static boolean takes(Intent intent) {
        return asks(intent) && SystemFeatures.has(PackageManager.FEATURE_CAMERA_ANY, 0);
    }

    private static boolean asks(Intent intent) {
        if (intent == null || intent.getSelector() != null
                || !MediaStore.ACTION_IMAGE_CAPTURE.equals(intent.getAction())
                        && !MediaStore.ACTION_IMAGE_CAPTURE_SECURE.equals(intent.getAction())) {
            return false;
        }
        ComponentName cn = intent.getComponent();
        return cn != null ? component().equals(cn)
                : intent.getPackage() == null || Packages.FRAMEWORK.equals(intent.getPackage());
    }

    static ResolveInfo info() {
        ActivityInfo a = new ActivityInfo();
        a.packageName = Packages.FRAMEWORK;
        a.name = ACTIVITY;
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.applicationInfo = PlatformPackage.applicationInfo();
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = a;
        ri.isDefault = true;
        return ri;
    }

    /** Where the app wants the picture, or null: in the result. */
    private static Uri output(Intent intent) {
        Uri uri = intent.getParcelableExtra(MediaStore.EXTRA_OUTPUT, Uri.class);
        return uri != null ? ContentProvider.getUriWithoutUserId(uri) : null;
    }

    /**
     * Why the app {@code packageName} may not start {@code intent}, or
     * null: as on Android, it declares the camera permission and was not
     * granted it.
     */
    String denied(int uid, String packageName, Intent intent) {
        if (MediaStore.ACTION_IMAGE_CAPTURE.equals(intent.getAction())
                && declares(packageName, Manifest.permission.CAMERA)
                && Permissions.check(Manifest.permission.CAMERA, uid)
                        != PackageManager.PERMISSION_GRANTED) {
            return "Permission Denial: starting " + Links.describe(intent) + " from "
                    + packageName + " (uid=" + uid + ") with revoked permission "
                    + Manifest.permission.CAMERA;
        }
        return null;
    }

    /** A SecurityException when {@code uid} may not give away where the picture goes. */
    void checkOutput(int uid, Intent intent) {
        Uri uri = output(intent);
        if (uri != null && ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())
                && !mUriGrants.mayWrite(uri, uid)) {
            throw new SecurityException("UID " + uid + " does not have permission to " + uri);
        }
    }

    private boolean declares(String packageName, String permission) {
        PackageInfo pi = mPackages.packageInfo(packageName, PackageManager.GET_PERMISSIONS);
        if (pi != null && pi.requestedPermissions != null) {
            for (String p : pi.requestedPermissions) {
                if (permission.equals(p)) {
                    return true;
                }
            }
        }
        return false;
    }

    /** What the app gets: whether a picture was taken, and the result's data or null. */
    static final class Answer {
        final boolean taken;
        final Intent data;

        Answer(boolean taken, Intent data) {
            this.taken = taken;
            this.data = data;
        }
    }

    /**
     * Has the user take a picture for {@code caller}, on a thread of its
     * own, and gives {@code answer} the outcome.
     */
    void start(BrokerCodec.Caller caller, Intent intent, Consumer<Answer> answer) {
        Thread t = new Thread(() -> {
            Answer a = new Answer(false, null);
            try {
                a = take(caller, intent);
                Slog.i(TAG, "picture for " + caller.packageName + ": "
                        + (a.taken ? "taken" : "none"));
            } catch (IOException | RemoteException | RuntimeException e) {
                Slog.w(TAG, "picture for " + caller.packageName + " failed: " + e.getMessage());
            } finally {
                answer.accept(a);
            }
        }, "andruna-picture-" + caller.packageName);
        t.setDaemon(true);
        t.start();
    }

    private Answer take(BrokerCodec.Caller caller, Intent intent)
            throws IOException, RemoteException {
        Uri uri = output(intent);
        if (uri != null && !ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
            // Before the user takes a picture that goes nowhere. Android 7
            // and later stop such an intent in the app itself.
            Missing.count(caller.uid, "capture.output." + uri.getScheme());
            throw new IOException("pictures are written to content:// addresses, not "
                    + uri.getScheme());
        }
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        // No time limit: the user decides.
        BrokerCodec.Message r = b.call(BrokerCodec.call(BrokerCodec.TAKE_PICTURE, caller), 0);
        if (r.kind == BrokerCodec.DONE) {
            return new Answer(false, null);
        }
        if (r.kind != BrokerCodec.HANDLE) {
            throw new IOException("sysd answered " + r.kind + " to a picture");
        }
        try (ParcelFileDescriptor picture = Broker.adopt(r, "r")) {
            if (uri == null) {
                return new Answer(true, new Intent("inline-data")
                        .putExtra("data", thumbnail(picture)));
            }
            // The app may have lost its access while the window was open.
            if (!mUriGrants.mayWrite(uri, caller.uid)) {
                throw new SecurityException(caller.packageName + " may no longer write " + uri);
            }
            write(caller, picture, uri);
            return new Answer(true, null);
        }
    }

    private void write(BrokerCodec.Caller caller, ParcelFileDescriptor picture, Uri uri)
            throws IOException, RemoteException {
        AssetFileDescriptor opened = mContent.openWrite(caller, uri, "capture.systemProvider");
        if (opened == null) {
            throw new IOException(uri.getAuthority() + " opened nothing");
        }
        try (AssetFileDescriptor out = opened;
                InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(picture.dup());
                FileOutputStream os = out.createOutputStream()) {
            long n = in.transferTo(os);
            os.flush();
            if (out.getStartOffset() == 0) {
                try {
                    // A provider need not empty the file for "w".
                    Os.ftruncate(os.getFD(), n);
                } catch (ErrnoException e) {
                    // Not a file: a pipe of the provider.
                }
            }
        }
    }

    /** The factor that brings {@code width} x {@code height} to at most {@code pixels}. */
    static double scale(int width, int height, int pixels) {
        double all = (double) width * height;
        return all <= pixels ? 1 : Math.sqrt(pixels / all);
    }

    /** The largest picture read into the system server's memory; a camera's are smaller. */
    private static final long MAX_IN_MEMORY = 48 << 20;

    private static Bitmap thumbnail(ParcelFileDescriptor picture) throws IOException {
        long size = picture.getStatSize();
        if (size > MAX_IN_MEMORY) {
            throw new IOException("a picture of " + size + " bytes is too large for a small one");
        }
        byte[] data;
        try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(picture.dup())) {
            data = in.readAllBytes();
        }
        BitmapFactory.Options o = new BitmapFactory.Options();
        o.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(data, 0, data.length, o);
        if (o.outWidth <= 0 || o.outHeight <= 0) {
            throw new IOException("the picture cannot be read");
        }
        double scale = scale(o.outWidth, o.outHeight, THUMBNAIL_PIXELS);
        int width = Math.max(1, (int) (o.outWidth * scale));
        int height = Math.max(1, (int) (o.outHeight * scale));
        o.inJustDecodeBounds = false;
        o.inSampleSize = Integer.highestOneBit(Math.max(1, (int) (1 / scale)));
        Bitmap b = BitmapFactory.decodeByteArray(data, 0, data.length, o);
        if (b == null) {
            throw new IOException("the picture cannot be read");
        }
        return Bitmap.createScaledBitmap(b, width, height, true);
    }
}
