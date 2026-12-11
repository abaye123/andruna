package org.andruna.server;

import android.app.ContentProviderHolder;
import android.app.Notification;
import android.content.AttributionSource;
import android.content.res.AssetFileDescriptor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Bundle;
import android.os.Process;
import android.util.Slog;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.util.Arrays;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.function.Function;

/**
 * A notification's images for its line to sysd (ADR 0200). A resource icon
 * is only named: sysd draws it from the app's APKs. Bitmaps, encoded images
 * and images behind a content address are decoded here, made no larger than
 * Windows shows them, and sent.
 */
final class NotificationImages {
    private static final String TAG = "AndrunaNotifications";

    /** Longest side of an icon sent: twice the logo Windows shows at 200%. */
    private static final int ICON_SIZE = 192;
    /** Longest side of a picture: the 364 px Windows shows it at, at 200%. */
    private static final int PICTURE_SIZE = 728;
    /** Largest encoded image read from an app. */
    private static final int MAX_READ = 16 * 1024 * 1024;
    /** How long an app's provider has to open and give an image. */
    private static final long PROVIDER_MS = 3000;

    /** The published provider of an authority, or null. */
    private final Function<String, ContentProviderHolder> mProviders;
    /** Reads from apps' providers, which may hang. */
    private final ExecutorService mReaders = Executors.newCachedThreadPool(r -> {
        Thread t = new Thread(r, "AndrunaNotificationImage");
        t.setDaemon(true);
        return t;
    });

    NotificationImages(Function<String, ContentProviderHolder> providers) {
        mProviders = providers;
    }

    /**
     * {@code icon} of a notification of {@code pkg} as the line names it,
     * or null without one that can be shown.
     */
    String icon(Icon icon, String pkg, int uid) {
        if (icon == null) {
            return null;
        }
        try {
            switch (icon.getType()) {
                case Icon.TYPE_RESOURCE: {
                    String from = icon.getResPackage();
                    return NotificationCodec.resourceIcon(
                            from == null || from.isEmpty() ? pkg : from, icon.getResId());
                }
                case Icon.TYPE_DATA: {
                    byte[] data = Arrays.copyOfRange(icon.getDataBytes(), icon.getDataOffset(),
                            icon.getDataOffset() + icon.getDataLength());
                    return NotificationCodec.imageIcon(png(decode(data, ICON_SIZE)), false);
                }
                case Icon.TYPE_BITMAP:
                    return NotificationCodec.imageIcon(png(icon.getBitmap()), false);
                case Icon.TYPE_ADAPTIVE_BITMAP:
                    return NotificationCodec.imageIcon(png(icon.getBitmap()), true);
                case Icon.TYPE_URI:
                case Icon.TYPE_URI_ADAPTIVE_BITMAP:
                    return NotificationCodec.imageIcon(
                            png(decode(read(icon.getUri(), pkg, uid), ICON_SIZE)),
                            icon.getType() == Icon.TYPE_URI_ADAPTIVE_BITMAP);
                default:
                    return null;
            }
        } catch (RuntimeException | LinkageError e) {
            Slog.w(TAG, pkg + ": notification icon not converted: " + e);
            return null;
        }
    }

    /** The big picture of {@code extras} (BigPictureStyle), encoded, or null. */
    @SuppressWarnings("deprecation")
    byte[] picture(Bundle extras, String pkg, int uid) {
        if (extras == null) {
            return null;
        }
        try {
            Bitmap b = extras.getParcelable(Notification.EXTRA_PICTURE, Bitmap.class);
            Icon icon = b != null ? null
                    : extras.getParcelable(Notification.EXTRA_PICTURE_ICON, Icon.class);
            if (icon != null) {
                switch (icon.getType()) {
                    case Icon.TYPE_BITMAP:
                    case Icon.TYPE_ADAPTIVE_BITMAP:
                        b = icon.getBitmap();
                        break;
                    case Icon.TYPE_DATA:
                        b = decode(Arrays.copyOfRange(icon.getDataBytes(), icon.getDataOffset(),
                                icon.getDataOffset() + icon.getDataLength()), PICTURE_SIZE);
                        break;
                    case Icon.TYPE_URI:
                    case Icon.TYPE_URI_ADAPTIVE_BITMAP:
                        b = decode(read(icon.getUri(), pkg, uid), PICTURE_SIZE);
                        break;
                    default:
                        Slog.w(TAG, pkg + ": a picture of its resources is not shown");
                }
            }
            b = scaled(b, PICTURE_SIZE);
            if (b == null) {
                return null;
            }
            byte[] out = encode(b, b.hasAlpha() ? Bitmap.CompressFormat.PNG
                    : Bitmap.CompressFormat.JPEG, 85);
            return out == null || out.length > NotificationCodec.MAX_PICTURE
                    ? encode(b, Bitmap.CompressFormat.JPEG, 60) : out;
        } catch (RuntimeException | LinkageError e) {
            Slog.w(TAG, pkg + ": notification picture not converted: " + e);
            return null;
        }
    }

    /** {@code data} decoded, at no more than twice {@code size} a side. */
    private static Bitmap decode(byte[] data, int size) {
        if (data == null) {
            return null;
        }
        BitmapFactory.Options o = new BitmapFactory.Options();
        o.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(data, 0, data.length, o);
        o.inJustDecodeBounds = false;
        o.inSampleSize = Math.max(1,
                Integer.highestOneBit(Math.max(1, Math.max(o.outWidth, o.outHeight) / size)));
        return BitmapFactory.decodeByteArray(data, 0, data.length, o);
    }

    private static Bitmap scaled(Bitmap b, int size) {
        if (b == null || b.getWidth() <= 0 || b.getHeight() <= 0) {
            return null;
        }
        if (b.getConfig() == Bitmap.Config.HARDWARE) {
            b = b.copy(Bitmap.Config.ARGB_8888, false);
        }
        float scale = (float) size / Math.max(b.getWidth(), b.getHeight());
        return scale >= 1f ? b : Bitmap.createScaledBitmap(b,
                Math.max(1, Math.round(b.getWidth() * scale)),
                Math.max(1, Math.round(b.getHeight() * scale)), true);
    }

    private static byte[] png(Bitmap b) {
        b = scaled(b, ICON_SIZE);
        return b != null ? encode(b, Bitmap.CompressFormat.PNG, 100) : null;
    }

    private static byte[] encode(Bitmap b, Bitmap.CompressFormat format, int quality) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        return b.compress(format, quality, out) ? out.toByteArray() : null;
    }

    /**
     * The bytes behind {@code uri} when the app {@code uid} that posted the
     * notification may read it: an address of its own provider, or of one
     * that is exported to it. Other addresses (a file, which Android's
     * status bar cannot read either, or one of Andruna's own providers) are
     * not followed: this process may read more than the app.
     */
    private byte[] read(Uri uri, String pkg, int uid) {
        if (uri == null || !"content".equals(uri.getScheme()) || uri.getAuthority() == null) {
            return null;
        }
        ContentProviderHolder h = mProviders.apply(uri.getAuthority());
        if (h == null || h.provider == null || h.info == null) {
            Slog.w(TAG, pkg + ": no provider runs for " + uri.getAuthority());
            return null;
        }
        boolean own = pkg.equals(h.info.packageName);
        boolean open = h.info.exported && (h.info.readPermission == null
                || Permissions.check(h.info.readPermission, uid)
                        == android.content.pm.PackageManager.PERMISSION_GRANTED);
        if (!own && !open) {
            Slog.w(TAG, pkg + ": may not read from " + uri.getAuthority());
            return null;
        }
        Future<byte[]> f = mReaders.submit(() -> {
            AttributionSource self = new AttributionSource.Builder(Process.myUid())
                    .setPackageName(Packages.FRAMEWORK).build();
            try (AssetFileDescriptor fd = h.provider.openAssetFile(self, uri, "r", null)) {
                if (fd == null) {
                    return null;
                }
                try (InputStream in = fd.createInputStream()) {
                    byte[] b = in.readNBytes(MAX_READ + 1);
                    return b.length <= MAX_READ ? b : null;
                }
            }
        });
        try {
            return f.get(PROVIDER_MS, TimeUnit.MILLISECONDS);
        } catch (Exception e) {
            f.cancel(true);
            Slog.w(TAG, pkg + ": cannot read an image from " + uri.getAuthority() + ": " + e);
            return null;
        }
    }
}
