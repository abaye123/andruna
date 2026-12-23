package org.andruna.camera;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.SurfaceTexture;
import android.graphics.YuvImage;
import android.hardware.Camera;
import android.hardware.camera2.CameraManager;
import android.media.CamcorderProfile;
import android.media.ExifInterface;
import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaRecorder;
import android.net.Uri;
import android.os.Bundle;
import android.os.SystemClock;
import android.provider.MediaStore;
import android.util.Log;
import android.view.SurfaceView;
import android.view.TextureView;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The camera and the CAMERA runtime permission (ADR 0151). On start it
 * reports the camera features, the cameras the legacy API and Camera2 list,
 * whether it holds the permission and whether a camera opens without it
 * (it must not), then asks for the permission. With the result it reports
 * the permission again and, when granted, opens and releases every camera
 * after reading its parameters (as apps do at start; nothing may be asked
 * for that, ADR 0175), then opens the back camera, receives
 * preview frames (their arrival times must increase) into callback
 * buffers while a TextureView on screen is the preview target, reads the
 * TextureView's pixels back (they must show the camera's picture, not
 * black), takes a JPEG picture, and opens the front camera for a few frames
 * with a SurfaceTexture nobody draws as the target.
 *
 * <p>Each event is logged as a warning ("camera-app: ..."), which sysd's
 * log keeps; crates/andruna-sysd/tests/camera_app.rs answers the
 * permission dialog and reads them. On a PC without a camera the lists are
 * empty and the test says so.
 */
public class MainActivity extends Activity {
    static final String TAG = "CameraApp";
    static final int REQUEST = 9;
    static final int FRAMES = 10;
    long mStart;
    static TextureView sView;
    /** In no window: its holder never has a surface. */
    static SurfaceView sUnattached;
    static final CountDownLatch sViewReady = new CountDownLatch(1);
    static MainActivity sActivity;

    void report(String what) {
        Log.w(TAG, "camera-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    String held() {
        return checkSelfPermission(Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED ? "granted" : "denied";
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        sActivity = this;
        sView = new TextureView(this);
        sUnattached = new SurfaceView(this);
        sView.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            public void onSurfaceTextureAvailable(SurfaceTexture t, int w, int h) {
                sViewReady.countDown();
            }
            public void onSurfaceTextureSizeChanged(SurfaceTexture t, int w, int h) {}
            public boolean onSurfaceTextureDestroyed(SurfaceTexture t) {
                return true;
            }
            public void onSurfaceTextureUpdated(SurfaceTexture t) {}
        });
        setContentView(sView);
        PackageManager pm = getPackageManager();
        report("features any=" + pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
                + " back=" + pm.hasSystemFeature(PackageManager.FEATURE_CAMERA)
                + " front=" + pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_FRONT));
        int n = Camera.getNumberOfCameras();
        StringBuilder s = new StringBuilder("legacy cameras=" + n);
        for (int i = 0; i < n; i++) {
            Camera.CameraInfo info = new Camera.CameraInfo();
            Camera.getCameraInfo(i, info);
            s.append(' ').append(info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT
                    ? "front" : "back").append(':').append(info.orientation);
        }
        report(s.toString());
        try {
            CameraManager cm = getSystemService(CameraManager.class);
            report("camera2 ids=" + String.join(",", cm.getCameraIdList()) + ";");
        } catch (Exception e) {
            report("camera2 threw " + e);
        }
        report("permission " + held());
        if (n > 0 && held().equals("denied")) {
            report("open before " + tryOpen(0));
        }
        requestPermissions(new String[] {Manifest.permission.CAMERA}, REQUEST);
    }

    static String tryOpen(int id) {
        try {
            Camera c = Camera.open(id);
            c.release();
            return "opened";
        } catch (RuntimeException e) {
            return "threw " + e.getMessage();
        }
    }

    /** Opens a camera, reads its parameters and releases it. */
    static String probe(int id) {
        try {
            Camera c = Camera.open(id);
            int sizes = c.getParameters().getSupportedPictureSizes().size();
            c.release();
            return sizes > 0 ? "read" : "no sizes";
        } catch (RuntimeException e) {
            return "threw " + e.getMessage();
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        StringBuilder s = new StringBuilder("result " + code);
        for (int i = 0; i < names.length; i++) {
            s.append(' ').append(names[i]).append('=').append(
                    results[i] == PackageManager.PERMISSION_GRANTED ? "granted" : "denied");
        }
        report(s.toString());
        report("permission after " + held());
        new Thread(() -> {
            if (Camera.getNumberOfCameras() == 0) {
                report("no camera");
            } else if (held().equals("granted")) {
                StringBuilder probe = new StringBuilder("probe");
                for (int i = 0; i < Camera.getNumberOfCameras(); i++) {
                    probe.append(' ').append(i).append(':').append(probe(i));
                }
                report(probe.toString());
                report("back " + preview(0, true, true));
                report("recorded " + record());
                if (sPicture != null) {
                    report("saved " + save(sPicture));
                }
                if (Camera.getNumberOfCameras() > 1) {
                    report("front " + preview(1, false, false));
                }
            } else {
                report("open denied " + tryOpen(0));
            }
            report("done");
            finish();
        }).start();
    }

    static MediaRecorder videoOf(Camera c, CamcorderProfile p, File file) throws Exception {
        MediaRecorder r = new MediaRecorder();
        r.setCamera(c);
        r.setVideoSource(MediaRecorder.VideoSource.CAMERA);
        r.setOutputFormat(p.fileFormat);
        r.setVideoSize(p.videoFrameWidth, p.videoFrameHeight);
        r.setVideoEncoder(p.videoCodec);
        r.setOutputFile(file.getPath());
        r.prepare();
        return r;
    }

    /**
     * Releases the camera on another thread while its recording stops, then
     * starts a recording of the released camera, twice: what start says.
     */
    String recordReleased(Camera c, CamcorderProfile p) throws Exception {
        File file = new File(getFilesDir(), "released.mp4");
        // The callback uses the camera, which it may not after the release.
        c.setPreviewCallback(null);
        MediaRecorder r = videoOf(c, p, file);
        r.start();
        Thread.sleep(500);
        Thread t = new Thread(c::release);
        t.start();
        try {
            r.stop();
        } catch (RuntimeException e) {
            // No picture came before the release.
        }
        t.join();
        r.release();
        r = videoOf(c, p, file);
        String said = "";
        for (int i = 0; i < 2; i++) {
            try {
                r.start();
                said += "started,";
            } catch (IllegalStateException e) {
                said += e.getMessage().replace(' ', '_') + ",";
            }
        }
        r.release();
        return said;
    }

    static final int GW = 8, GH = 6;
    /** The back camera's picture. */
    static volatile byte[] sPicture;

    /**
     * Records the back camera without sound, as camera apps of the legacy
     * API do, and reads the file back: its size, pictures and the mean
     * luma of the last one next to the preview's.
     */
    String record() {
        Camera c = null;
        MediaRecorder r = new MediaRecorder();
        MediaExtractor ex = new MediaExtractor();
        MediaCodec dec = null;
        try {
            CamcorderProfile p = CamcorderProfile.get(0, CamcorderProfile.QUALITY_480P);
            boolean all = CamcorderProfile.hasProfile(0, CamcorderProfile.QUALITY_HIGH)
                    && !CamcorderProfile.hasProfile(0, CamcorderProfile.QUALITY_TIME_LAPSE_HIGH)
                    && CamcorderProfile.getAll("0", CamcorderProfile.QUALITY_480P)
                            .getVideoProfiles().get(0).getWidth() == p.videoFrameWidth;
            c = Camera.open(0);
            int[] luma = {-1};
            c.setPreviewCallback((data, cam) -> {
                Camera.Size s = cam.getParameters().getPreviewSize();
                long sum = 0;
                int n = 0;
                for (int i = 0; i < s.width * s.height; i += 97, n++) sum += data[i] & 0xff;
                luma[0] = (int) (sum / n);
            });
            c.unlock();
            File file = new File(getFilesDir(), "video.mp4");
            r.setCamera(c);
            r.setVideoSource(MediaRecorder.VideoSource.CAMERA);
            r.setOutputFormat(p.fileFormat);
            r.setVideoSize(p.videoFrameWidth, p.videoFrameHeight);
            r.setVideoFrameRate(p.videoFrameRate);
            r.setVideoEncodingBitRate(p.videoBitRate);
            r.setVideoEncoder(p.videoCodec);
            r.setOutputFile(file.getPath());
            r.prepare();
            r.start();
            Thread.sleep(3000);
            r.stop();
            c.lock();
            c.stopPreview();
            String released = recordReleased(c, p);

            ex.setDataSource(file.getPath());
            MediaFormat f = ex.getTrackFormat(0);
            ex.selectTrack(0);
            dec = MediaCodec.createDecoderByType(f.getString(MediaFormat.KEY_MIME));
            dec.configure(f, null, null, 0);
            dec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            int frames = 0, mean = -1;
            boolean fed = false;
            long end = SystemClock.uptimeMillis() + 20000;
            while (SystemClock.uptimeMillis() < end) {
                int in = fed ? -1 : dec.dequeueInputBuffer(10000);
                if (in >= 0) {
                    int k = ex.readSampleData(dec.getInputBuffer(in), 0);
                    fed = k < 0;
                    dec.queueInputBuffer(in, 0, Math.max(k, 0), Math.max(ex.getSampleTime(), 0),
                            fed ? MediaCodec.BUFFER_FLAG_END_OF_STREAM : 0);
                    ex.advance();
                }
                int out = dec.dequeueOutputBuffer(info, 10000);
                if (out < 0) continue;
                if (info.size > 0) {
                    frames++;
                    try (Image image = dec.getOutputImage(out)) {
                        ByteBuffer y = image.getPlanes()[0].getBuffer();
                        int stride = image.getPlanes()[0].getRowStride();
                        long sum = 0;
                        int n = 0;
                        for (int v = 0; v < image.getHeight(); v += 7) {
                            for (int u = 0; u < image.getWidth(); u += 7, n++) {
                                sum += y.get(v * stride + u) & 0xff;
                            }
                        }
                        mean = (int) (sum / n);
                    }
                }
                dec.releaseOutputBuffer(out, false);
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) break;
            }
            return "frames=" + frames + " size=" + f.getInteger(MediaFormat.KEY_WIDTH) + "x"
                    + f.getInteger(MediaFormat.KEY_HEIGHT) + " profile=" + p.videoFrameWidth + "x"
                    + p.videoFrameHeight + " profiles=" + all + " luma=" + mean + " preview="
                    + luma[0] + " released=" + released;
        } catch (Exception e) {
            Log.w("CameraTest", "record", e);
            return "threw " + e;
        } finally {
            r.release();
            ex.release();
            if (dec != null) dec.release();
            if (c != null) c.release();
        }
    }

    /** The item's row: {_data, _size, relative_path, _display_name}, or null. */
    String[] row(Uri item, Bundle args) {
        String[] cols = {MediaStore.MediaColumns.DATA, MediaStore.MediaColumns.SIZE,
                MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.DISPLAY_NAME};
        try (Cursor c = getContentResolver().query(item, cols, args, null)) {
            if (c == null || !c.moveToFirst()) {
                return null;
            }
            return new String[] {c.getString(0), c.getString(1), c.getString(2),
                    c.getString(3)};
        }
    }

    static byte[] readAll(InputStream in) throws Exception {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        for (int n; (n = in.read(buf)) > 0; ) {
            b.write(buf, 0, n);
        }
        return b.toByteArray();
    }

    /**
     * Saves the picture as a camera app does on Android 10 and later: a
     * pending item in DCIM, its file written, then published; then reads
     * it back through the store and through its path.
     */
    String save(byte[] jpeg) {
        ContentResolver cr = getContentResolver();
        try {
            ContentValues v = new ContentValues();
            v.put(MediaStore.MediaColumns.DISPLAY_NAME, "IMG_andruna");
            v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
            v.put(MediaStore.MediaColumns.RELATIVE_PATH, "DCIM/Camera");
            v.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri item = cr.insert(MediaStore.Images.Media.getContentUri(
                    MediaStore.VOLUME_EXTERNAL_PRIMARY), v);
            if (item == null) {
                return "insert=null";
            }
            // Not in its collection, but there at its own address.
            Uri images = MediaStore.Images.Media.getContentUri(
                    MediaStore.VOLUME_EXTERNAL_PRIMARY);
            Bundle pending = new Bundle();
            pending.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, "_id=?");
            pending.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS,
                    new String[] {item.getLastPathSegment()});
            boolean hidden = row(images, pending) == null && row(item, null) != null;
            pending.putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE);
            boolean seen = row(images, pending) != null;
            try (OutputStream out = cr.openOutputStream(item)) {
                out.write(jpeg);
            }
            ContentValues done = new ContentValues();
            done.put(MediaStore.MediaColumns.IS_PENDING, 0);
            int updated = cr.update(item, done, null, null);
            String[] r = row(item, null);
            byte[] back;
            try (InputStream in = cr.openInputStream(item)) {
                back = readAll(in);
            }
            byte[] file;
            try (InputStream in = new FileInputStream(new File(r[0]))) {
                file = readAll(in);
            }
            // A second picture of the same name gets its own file.
            ContentValues again = new ContentValues(v);
            again.put(MediaStore.MediaColumns.IS_PENDING, 0);
            Uri second = cr.insert(MediaStore.Images.Media.getContentUri(
                    MediaStore.VOLUME_EXTERNAL_PRIMARY), again);
            String[] r2 = second != null ? row(second, null) : null;
            int deleted = second != null ? cr.delete(second, null, null) : 0;
            boolean gone = r2 != null && !new File(r2[0]).exists();
            int listed = 0;
            try (Cursor c = cr.query(MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                    new String[] {MediaStore.MediaColumns._ID},
                    MediaStore.MediaColumns.RELATIVE_PATH + " LIKE ?",
                    new String[] {"DCIM/%"}, MediaStore.MediaColumns.DATE_ADDED + " DESC")) {
                listed = c == null ? -1 : c.getCount();
            }
            return "uri=" + item.getPath().replaceAll("[0-9]+$", "N") + " hidden=" + hidden
                    + " pending_seen=" + seen + " updated=" + updated + " path=" + r[0]
                    + " size=" + r[1] + " dir=" + r[2] + " name=" + r[3]
                    + " store_same=" + Arrays.equals(back, jpeg)
                    + " file_same=" + Arrays.equals(file, jpeg)
                    + " second=" + (r2 == null ? "null" : r2[3])
                    + " deleted=" + deleted + " gone=" + gone + " listed=" + listed;
        } catch (Exception e) {
            Log.w("CameraTest", "save", e);
            return "threw " + e;
        }
    }

    /** The mean luma of one cell of a GW x GH grid over an NV21 frame, 0..255. */
    static int cellLuma(byte[] data, int w, int h, int gx, int gy) {
        long sum = 0;
        int n = 0;
        for (int y = gy * h / GH; y < (gy + 1) * h / GH; y += 4) {
            for (int x = gx * w / GW; x < (gx + 1) * w / GW; x += 4) {
                sum += data[y * w + x] & 0xff;
                n++;
            }
        }
        int yv = (int) (sum / Math.max(n, 1));
        return Math.max(0, Math.min(255, (yv - 16) * 255 / 219));
    }

    /** Opens camera `id`, receives FRAMES preview frames; a summary line. */
    static String preview(int id, boolean picture, boolean onScreen) {
        Camera c;
        try {
            c = Camera.open(id);
        } catch (RuntimeException e) {
            return "open threw " + e.getMessage();
        }
        try {
            Camera.Parameters p = c.getParameters();
            Camera.Size size = p.getPreviewSize();
            for (Camera.Size z : p.getSupportedPreviewSizes()) {
                if (z.width == 640 && z.height == 480) size = z;
            }
            p.setPreviewSize(size.width, size.height);
            c.setParameters(p);
            int bytes = size.width * size.height * 3 / 2;
            for (int i = 0; i < 3; i++) c.addCallbackBuffer(new byte[bytes]);
            List<Long> times = new ArrayList<>();
            CountDownLatch frames = new CountDownLatch(FRAMES);
            int[] luma = new int[1];
            // The last frame's luma on an 8x6 grid, as 0..255 (limited
            // range expanded), to compare with what the view shows.
            int[] grid = new int[GW * GH];
            int w = size.width, h = size.height;
            String[] yuv = {null};
            c.setPreviewCallbackWithBuffer((data, cam) -> {
                // The mean luma of the frame (NV21: the Y plane first).
                long sum = 0;
                int n = 0;
                for (int y = 0; y < h; y += 8) {
                    for (int x = 0; x < w; x += 8) {
                        sum += data[y * w + x] & 0xff;
                        n++;
                    }
                }
                // The frame as a JPEG picture, as code scanners make one.
                if (yuv[0] == null) {
                    ByteArrayOutputStream out = new ByteArrayOutputStream();
                    boolean ok = new YuvImage(data, ImageFormat.NV21, w, h, null)
                            .compressToJpeg(new Rect(0, 0, w, h), 90, out);
                    Bitmap b = BitmapFactory.decodeByteArray(out.toByteArray(), 0, out.size());
                    int diff = 0;
                    for (int gy = 0; b != null && gy < GH; gy++) {
                        for (int gx = 0; gx < GW; gx++) {
                            int x = (2 * gx + 1) * w / (2 * GW), y = (2 * gy + 1) * h / (2 * GH);
                            int px = b.getPixel(x, y);
                            int l = (Color.red(px) * 299 + Color.green(px) * 587
                                    + Color.blue(px) * 114) / 1000;
                            diff = Math.max(diff, Math.abs(l - (data[y * w + x] & 0xff)));
                        }
                    }
                    yuv[0] = ok + "," + (b == null ? "none"
                            : b.getWidth() + "x" + b.getHeight()) + "," + diff;
                }
                synchronized (times) {
                    times.add(SystemClock.elapsedRealtimeNanos());
                    luma[0] = (int) (sum / Math.max(n, 1));
                    for (int gy = 0; gy < GH; gy++) {
                        for (int gx = 0; gx < GW; gx++) {
                            grid[gy * GW + gx] = cellLuma(data, w, h, gx, gy);
                        }
                    }
                }
                frames.countDown();
                cam.addCallbackBuffer(data);
            });
            // A holder without a surface yet is no preview target, and no
            // error (apps set it before surfaceCreated).
            String holder;
            try {
                c.setPreviewDisplay(sUnattached.getHolder());
                holder = "ok";
            } catch (java.io.IOException e) {
                holder = "threw";
            }
            SurfaceTexture texture = null;
            if (onScreen) {
                if (!sViewReady.await(30, TimeUnit.SECONDS)) return "no TextureView";
                c.setPreviewTexture(sView.getSurfaceTexture());
            } else {
                texture = new SurfaceTexture(0);
                texture.setDefaultBufferSize(size.width, size.height);
                c.setPreviewTexture(texture);
            }
            c.startPreview();
            boolean all = frames.await(60, TimeUnit.SECONDS);
            // One callback, once the lens stands still.
            CountDownLatch focused = new CountDownLatch(1);
            boolean[] sharp = new boolean[1];
            long asked = SystemClock.elapsedRealtime();
            c.autoFocus((success, cam) -> {
                sharp[0] = success;
                focused.countDown();
            });
            String focus = " modes=" + String.join(",", p.getSupportedFocusModes())
                    + " focused=" + (focused.await(20, TimeUnit.SECONDS) ? sharp[0] : "never")
                    + " focus_ms=" + (SystemClock.elapsedRealtime() - asked);
            String shown = "";
            if (onScreen) {
                // Let the view draw the newest frame, then read it back.
                Thread.sleep(500);
                int[] seen = new int[3];
                int[] want;
                synchronized (times) {
                    want = grid.clone();
                }
                CountDownLatch read = new CountDownLatch(1);
                sActivity.runOnUiThread(() -> {
                    Bitmap b = sView.getBitmap(64, 48);
                    if (b != null) {
                        long sum = 0;
                        int lit = 0;
                        for (int y = 0; y < 48; y++) {
                            for (int x = 0; x < 64; x++) {
                                int px = b.getPixel(x, y);
                                int l = (((px >> 16) & 0xff) * 3 + ((px >> 8) & 0xff) * 6
                                        + (px & 0xff)) / 10;
                                sum += l;
                                if (l > 16) lit++;
                            }
                        }
                        seen[0] = (int) (sum / (64 * 48));
                        seen[1] = lit * 100 / (64 * 48);
                        // The view's luma on the same grid against the
                        // last frame's: the mean difference.
                        int diff = 0;
                        for (int gy = 0; gy < GH; gy++) {
                            for (int gx = 0; gx < GW; gx++) {
                                long cs = 0;
                                for (int y = gy * 8; y < gy * 8 + 8; y++) {
                                    for (int x = gx * 8; x < gx * 8 + 8; x++) {
                                        int q = b.getPixel(x, y);
                                        cs += (((q >> 16) & 0xff) * 3 + ((q >> 8) & 0xff) * 6
                                                + (q & 0xff)) / 10;
                                    }
                                }
                                diff += Math.abs((int) (cs / 64) - want[gy * GW + gx]);
                            }
                        }
                        seen[2] = diff / (GW * GH);
                    }
                    read.countDown();
                });
                read.await(10, TimeUnit.SECONDS);
                shown = " shown=" + seen[0] + " lit=" + seen[1] + " diff=" + seen[2];
            }
            c.stopPreview();
            boolean increasing = true;
            synchronized (times) {
                for (int i = 1; i < times.size(); i++) {
                    if (times.get(i) <= times.get(i - 1)) increasing = false;
                }
            }
            String r = "frames=" + times.size() + " all=" + all + " increasing=" + increasing
                    + " size=" + size.width + "x" + size.height + " format="
                    + p.getPreviewFormat() + " focus=" + p.getFocusMode() + focus + " yuv=" + yuv[0] + " luma=" + luma[0]
                    + " holder=" + holder + shown;
            if (picture) {
                Camera.Parameters turned = c.getParameters();
                turned.setRotation(270);
                c.setParameters(turned);
                byte[][] jpeg = new byte[1][];
                CountDownLatch taken = new CountDownLatch(1);
                c.takePicture(null, null, (data, cam) -> {
                    jpeg[0] = data;
                    taken.countDown();
                });
                taken.await(60, TimeUnit.SECONDS);
                byte[] j = jpeg[0];
                r += " jpeg=" + (j == null ? 0 : j.length) + " soi="
                        + (j != null && j.length > 2 && (j[0] & 0xff) == 0xff
                                && (j[1] & 0xff) == 0xd8)
                        + " orientation=" + (j == null ? -1 : new ExifInterface(
                                new ByteArrayInputStream(j)).getAttributeInt(
                                        ExifInterface.TAG_ORIENTATION, 0));
                sPicture = j;
            }
            if (texture != null) texture.release();
            return r;
        } catch (Exception e) {
            return "threw " + e;
        } finally {
            c.release();
        }
    }
}
