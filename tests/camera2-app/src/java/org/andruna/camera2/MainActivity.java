package org.andruna.camera2;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.ImageFormat;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CameraMetadata;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.TotalCaptureResult;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.ExifInterface;
import android.media.Image;
import android.media.ImageReader;
import android.media.ImageWriter;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.provider.MediaStore;
import android.util.Log;
import android.util.Range;
import android.util.Size;
import android.util.SparseArray;
import android.view.Surface;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executor;
import java.util.concurrent.TimeUnit;

/**
 * Camera2 on the PC's cameras (ADR 0156). On start it reports the camera
 * ids and each camera's characteristics, whether a camera opens without
 * the CAMERA permission (it must not), then asks for the permission. When
 * granted it opens and closes every camera (as apps do at start; nothing
 * may be asked for that, ADR 0175), then opens the first camera, configures
 * a session with a
 * SurfaceTexture, a YUV_420_888 ImageReader and a JPEG ImageReader, runs a
 * repeating preview request to the first two (the frames' and results'
 * timestamps must increase), takes a still capture to the JPEG reader and
 * saves the picture through the media store, reading it back. When the
 * camera is lost before its first frame (the user cancelled) it reports
 * that and falls back to the next camera.
 *
 * <p>Each event is logged as a warning ("camera2-app: ..."), which sysd's
 * log keeps; crates/andruna-sysd/tests/camera2_app.rs answers the
 * permission dialog and reads them. On a PC without a camera the id list is
 * empty and the test says so.
 */
public class MainActivity extends Activity {
    static final String TAG = "Camera2App";
    static final int REQUEST = 9;
    static final int FRAMES = 10;
    long mStart;
    CameraManager mManager;
    HandlerThread mThread;
    Handler mHandler;
    /** Why the open camera was lost ("disconnected", "error N"), or null. */
    volatile String mLost;
    /** The preview wait of the open camera, ended when it is lost. */
    volatile CountDownLatch mWait;

    void lost(String why) {
        mLost = why;
        CountDownLatch w = mWait;
        while (w != null && w.getCount() > 0) w.countDown();
    }

    void report(String what) {
        Log.w(TAG, "camera2-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    String held() {
        return checkSelfPermission(Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED ? "granted" : "denied";
    }

    static String sizes(Size[] s) {
        if (s == null) return "null";
        StringBuilder b = new StringBuilder();
        for (Size z : s) {
            if (b.length() > 0) b.append(',');
            b.append(z.getWidth()).append('x').append(z.getHeight());
        }
        return b.toString();
    }

    String describe(String id) throws Exception {
        CameraCharacteristics c = mManager.getCameraCharacteristics(id);
        StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        Range<Integer>[] fps = c.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES);
        return "id=" + id
                + " level=" + c.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL)
                + " facing=" + c.get(CameraCharacteristics.LENS_FACING)
                + " caps=" + Arrays.toString(
                        c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES))
                        .replace(" ", "")
                + " af=" + Arrays.toString(c.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES))
                        .replace(" ", "")
                + " flash=" + c.get(CameraCharacteristics.FLASH_INFO_AVAILABLE)
                + " orientation=" + c.get(CameraCharacteristics.SENSOR_ORIENTATION)
                + " fps=" + Arrays.toString(fps).replace(" ", "")
                + " yuv=" + sizes(map.getOutputSizes(ImageFormat.YUV_420_888))
                + " jpeg=" + sizes(map.getOutputSizes(ImageFormat.JPEG))
                + " texture=" + sizes(map.getOutputSizes(SurfaceTexture.class))
                + " array=" + c.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                        .toShortString()
                + " keys=" + c.getKeys().size();
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        mThread = new HandlerThread("camera2-app");
        mThread.start();
        mHandler = new Handler(mThread.getLooper());
        mManager = getSystemService(CameraManager.class);
        String[] ids = new String[0];
        try {
            ids = mManager.getCameraIdList();
            report("ids=" + String.join(",", ids) + ";");
            for (String id : ids) report("camera " + describe(id));
        } catch (Exception e) {
            Log.w(TAG, "list", e);
            report("list threw " + e);
        }
        report("permission " + held());
        if (ids.length > 0 && held().equals("denied")) {
            report("open before " + open(ids[0], null));
        }
        requestPermissions(new String[] {Manifest.permission.CAMERA}, REQUEST);
    }

    /** Opens camera `id`: "opened" with out[0] set, or why it did not. */
    String open(String id, CameraDevice[] out) {
        CountDownLatch done = new CountDownLatch(1);
        String[] why = {"timeout"};
        try {
            mManager.openCamera(id, new CameraDevice.StateCallback() {
                public void onOpened(CameraDevice d) {
                    why[0] = "opened";
                    if (out != null) out[0] = d; else d.close();
                    done.countDown();
                }
                public void onDisconnected(CameraDevice d) {
                    why[0] = "disconnected";
                    lost(why[0]);
                    d.close();
                    done.countDown();
                }
                public void onError(CameraDevice d, int error) {
                    why[0] = "error " + error;
                    lost(why[0]);
                    d.close();
                    done.countDown();
                }
            }, mHandler);
            done.await(30, TimeUnit.SECONDS);
            return why[0];
        } catch (Exception e) {
            return "threw " + e.getClass().getSimpleName();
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
        new Thread(() -> {
            try {
                String[] ids = mManager.getCameraIdList();
                if (ids.length == 0) {
                    report("no camera");
                } else if (held().equals("granted")) {
                    StringBuilder probe = new StringBuilder("probe");
                    for (String id : ids) {
                        probe.append(' ').append(id).append(':').append(open(id, null));
                    }
                    report(probe.toString());
                    for (String id : ids) {
                        if (capture(id)) break;
                    }
                } else {
                    report("open denied " + open(ids[0], null));
                }
            } catch (Exception e) {
                Log.w(TAG, "capture", e);
                report("threw " + e);
            }
            report("done");
            mThread.quitSafely();
            finish();
        }).start();
    }

    /** The size to use: 640x480 when the camera has it, else its smallest. */
    static Size pick(Size[] s) {
        Size best = s[0];
        for (Size z : s) {
            if (z.getWidth() == 640 && z.getHeight() == 480) return z;
            if ((long) z.getWidth() * z.getHeight()
                    < (long) best.getWidth() * best.getHeight()) best = z;
        }
        return best;
    }

    /** Previews and takes a picture; false when the camera was lost first. */
    boolean capture(String id) throws Exception {
        mLost = null;
        CameraCharacteristics ch = mManager.getCameraCharacteristics(id);
        StreamConfigurationMap map = ch.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        Size size = pick(map.getOutputSizes(ImageFormat.YUV_420_888));
        Size jpegSize = pick(map.getOutputSizes(ImageFormat.JPEG));
        CameraDevice[] dev = new CameraDevice[1];
        String opened = open(id, dev);
        report("capture open " + opened);
        if (dev[0] == null) return false;
        CameraDevice d = dev[0];
        SurfaceTexture texture = new SurfaceTexture(false);
        texture.setDefaultBufferSize(size.getWidth(), size.getHeight());
        Surface preview = new Surface(texture);
        List<Long> textureFrames = new ArrayList<>();
        texture.setOnFrameAvailableListener(t -> {
            synchronized (textureFrames) {
                textureFrames.add(SystemClock.elapsedRealtimeNanos());
            }
        }, mHandler);

        ImageReader yuv = ImageReader.newInstance(size.getWidth(), size.getHeight(),
                ImageFormat.YUV_420_888, 3);
        List<Long> yuvTimes = new ArrayList<>();
        String[] yuvShape = {""};
        CountDownLatch yuvFrames = new CountDownLatch(FRAMES);
        yuv.setOnImageAvailableListener(r -> {
            Image img = r.acquireLatestImage();
            if (img == null) return;
            Image.Plane[] p = img.getPlanes();
            // The mean luma, on a coarse grid.
            ByteBuffer y = p[0].getBuffer();
            long sum = 0;
            int n = 0;
            for (int row = 0; row < img.getHeight(); row += 8) {
                for (int col = 0; col < img.getWidth(); col += 8) {
                    sum += y.get(row * p[0].getRowStride() + col) & 0xff;
                    n++;
                }
            }
            synchronized (yuvTimes) {
                yuvTimes.add(img.getTimestamp());
                yuvShape[0] = "format=" + img.getFormat() + " size=" + img.getWidth() + "x"
                        + img.getHeight() + " planes=" + p.length + " strides="
                        + p[0].getPixelStride() + "," + p[1].getPixelStride() + ","
                        + p[2].getPixelStride() + " luma=" + (sum / Math.max(n, 1));
            }
            img.close();
            yuvFrames.countDown();
        }, mHandler);

        ImageReader jpeg = ImageReader.newInstance(jpegSize.getWidth(), jpegSize.getHeight(),
                ImageFormat.JPEG, 2);
        byte[][] picture = new byte[1][];
        CountDownLatch taken = new CountDownLatch(1);
        jpeg.setOnImageAvailableListener(r -> {
            Image img = r.acquireNextImage();
            if (img == null) return;
            ByteBuffer buf = img.getPlanes()[0].getBuffer();
            byte[] bytes = new byte[buf.remaining()];
            buf.get(bytes);
            img.close();
            picture[0] = bytes;
            taken.countDown();
        }, mHandler);

        Executor executor = mHandler::post;
        CameraCaptureSession[] session = new CameraCaptureSession[1];
        CountDownLatch configured = new CountDownLatch(1);
        List<OutputConfiguration> outputs = Arrays.asList(new OutputConfiguration(preview),
                new OutputConfiguration(yuv.getSurface()),
                new OutputConfiguration(jpeg.getSurface()));
        d.createCaptureSession(new SessionConfiguration(SessionConfiguration.SESSION_REGULAR,
                outputs, executor, new CameraCaptureSession.StateCallback() {
                    public void onConfigured(CameraCaptureSession s) {
                        session[0] = s;
                        configured.countDown();
                    }
                    public void onConfigureFailed(CameraCaptureSession s) {
                        configured.countDown();
                    }
                }));
        configured.await(30, TimeUnit.SECONDS);
        report("session " + (session[0] != null ? "configured" : "failed"));
        if (session[0] == null) {
            d.close();
            return true;
        }
        CameraCaptureSession s = session[0];

        // Repeating preview to the SurfaceTexture and the YUV reader.
        List<Long> resultTimes = new ArrayList<>();
        String[] state = {""};
        // The AF states after a trigger, each change once.
        List<Integer> triggered = new ArrayList<>();
        boolean[] watch = {false};
        CountDownLatch[] locked = {null};
        CaptureRequest.Builder pb = d.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
        pb.addTarget(preview);
        pb.addTarget(yuv.getSurface());
        mWait = yuvFrames;
        CameraCaptureSession.CaptureCallback repeating = new CameraCaptureSession.CaptureCallback() {
            public void onCaptureCompleted(CameraCaptureSession cs, CaptureRequest req,
                    TotalCaptureResult result) {
                synchronized (resultTimes) {
                    resultTimes.add(result.get(TotalCaptureResult.SENSOR_TIMESTAMP));
                    state[0] = "ae=" + result.get(TotalCaptureResult.CONTROL_AE_MODE)
                            + " af=" + result.get(TotalCaptureResult.CONTROL_AF_STATE);
                    if (!watch[0]) return;
                    Integer af = result.get(TotalCaptureResult.CONTROL_AF_STATE);
                    if (triggered.isEmpty()
                            || !triggered.get(triggered.size() - 1).equals(af)) {
                        triggered.add(af);
                    }
                    if (af == CaptureResult.CONTROL_AF_STATE_FOCUSED_LOCKED
                            || af == CaptureResult.CONTROL_AF_STATE_NOT_FOCUSED_LOCKED) {
                        locked[0].countDown();
                    }
                }
            }
        };
        s.setRepeatingRequest(pb.build(), repeating, mHandler);
        boolean all = yuvFrames.await(60, TimeUnit.SECONDS);
        mWait = null;
        if (mLost != null) {
            report("preview " + id + " lost " + mLost + " frames=" + yuvTimes.size());
            yuv.close();
            jpeg.close();
            preview.release();
            texture.release();
            return false;
        }
        String passive;
        synchronized (resultTimes) {
            passive = state[0];
        }
        int[] afModes = mManager.getCameraCharacteristics(id)
                .get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES);
        if (afModes[0] == CameraMetadata.CONTROL_AF_MODE_AUTO) {
            // Focus and lock, in the template's continuous mode and then in
            // AUTO: a trigger in one capture, then the states of the
            // repeating request, whose mode is the same.
            String states = "";
            for (int mode : new int[] {CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE,
                    CameraMetadata.CONTROL_AF_MODE_AUTO}) {
                pb.set(CaptureRequest.CONTROL_AF_MODE, mode);
                pb.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_IDLE);
                locked[0] = new CountDownLatch(1);
                s.setRepeatingRequest(pb.build(), repeating, mHandler);
                pb.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START);
                s.capture(pb.build(), new CameraCaptureSession.CaptureCallback() {
                    public void onCaptureCompleted(CameraCaptureSession cs, CaptureRequest req,
                            TotalCaptureResult result) {
                        synchronized (resultTimes) {
                            watch[0] = true;
                            triggered.add(result.get(TotalCaptureResult.CONTROL_AF_STATE));
                        }
                    }
                }, mHandler);
                locked[0].await(20, TimeUnit.SECONDS);
                synchronized (resultTimes) {
                    states += " " + mode + "=" + triggered;
                    triggered.clear();
                    watch[0] = false;
                }
            }
            report("focus passive " + passive + states);
        }
        // A stream the repeating request uses cannot be deleted.
        report("delete " + deleteInUse(d));
        report("query " + queryInUse(d, preview, yuvTimes));
        s.stopRepeating();
        synchronized (yuvTimes) {
            report("preview yuv=" + yuvTimes.size() + " all=" + all
                    + " increasing=" + increasing(yuvTimes) + " " + yuvShape[0]);
        }
        synchronized (textureFrames) {
            report("preview texture=" + textureFrames.size());
        }
        synchronized (resultTimes) {
            report("preview results=" + resultTimes.size()
                    + " increasing=" + increasing(resultTimes) + " " + state[0]);
        }

        // A still capture to the JPEG reader.
        CaptureRequest.Builder cb = d.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
        cb.addTarget(jpeg.getSurface());
        cb.set(CaptureRequest.JPEG_QUALITY, (byte) 90);
        cb.set(CaptureRequest.JPEG_ORIENTATION, 90);
        long[] stillTime = {0};
        s.capture(cb.build(), new CameraCaptureSession.CaptureCallback() {
            public void onCaptureCompleted(CameraCaptureSession cs, CaptureRequest req,
                    TotalCaptureResult result) {
                stillTime[0] = result.get(TotalCaptureResult.SENSOR_TIMESTAMP);
            }
        }, mHandler);
        taken.await(60, TimeUnit.SECONDS);
        byte[] j = picture[0];
        report("still jpeg=" + (j == null ? 0 : j.length) + " soi="
                + (j != null && j.length > 2 && (j[0] & 0xff) == 0xff && (j[1] & 0xff) == 0xd8)
                + " size=" + jpegSize.getWidth() + "x" + jpegSize.getHeight()
                + " orientation=" + (j == null ? -1 : new ExifInterface(
                        new ByteArrayInputStream(j)).getAttributeInt(
                                ExifInterface.TAG_ORIENTATION, 0)));
        s.close();
        d.close();
        yuv.close();
        jpeg.close();
        preview.release();
        texture.release();
        if (j != null) report("saved " + save(j));
        return true;
    }

    /**
     * Asks the device to delete the first configured stream while the
     * repeating request targets it, as the framework never does: through
     * the device's hidden fields, which only a test reaches for. The camera
     * service refuses it as Camera3Device::deleteStream does.
     */
    /**
     * Asks about a session with a Surface that the repeating request draws
     * into: the camera stays its producer, and the session goes on.
     */
    static String queryInUse(CameraDevice d, Surface preview, List<?> frames) throws Exception {
        SessionConfiguration config = new SessionConfiguration(SessionConfiguration.SESSION_REGULAR,
                Arrays.asList(new OutputConfiguration(preview)), Runnable::run,
                new CameraCaptureSession.StateCallback() {
                    public void onConfigured(CameraCaptureSession s) {}
                    public void onConfigureFailed(CameraCaptureSession s) {}
                });
        String s = "";
        // Many times: the camera would connect again with its next frame.
        for (int i = 0; i < 50 && !s.endsWith("another producer"); i++) {
            s = "supported=" + d.isSessionConfigurationSupported(config);
            try (ImageWriter w = ImageWriter.newInstance(preview, 1)) {
                s += " another producer";
            } catch (RuntimeException e) {
                s += " " + e.getMessage();
            }
        }
        int before;
        synchronized (frames) {
            before = frames.size();
        }
        for (int i = 0; i < 1000; i++) {
            synchronized (frames) {
                if (frames.size() >= before + 3) return s + ", frames go on";
            }
            Thread.sleep(10);
        }
        return s + ", no more frames";
    }

    static String deleteInUse(CameraDevice d) {
        try {
            Field outputs = d.getClass().getDeclaredField("mConfiguredOutputs");
            outputs.setAccessible(true);
            int stream = ((SparseArray<?>) outputs.get(d)).keyAt(0);
            Field remote = d.getClass().getDeclaredField("mRemoteDevice");
            remote.setAccessible(true);
            Object user = remote.get(d);
            user.getClass().getMethod("deleteStream", int.class).invoke(user, stream);
            return "done";
        } catch (InvocationTargetException e) {
            return "refused " + e.getCause().getClass().getSimpleName();
        } catch (ReflectiveOperationException | RuntimeException e) {
            return "unreachable " + e;
        }
    }

    static boolean increasing(List<Long> t) {
        for (int i = 1; i < t.size(); i++) {
            if (t.get(i) <= t.get(i - 1)) return false;
        }
        return true;
    }

    static byte[] readAll(InputStream in) throws Exception {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        for (int n; (n = in.read(buf)) > 0; ) b.write(buf, 0, n);
        return b.toByteArray();
    }

    /** Saves the picture in DCIM/Camera through the media store, reads it back. */
    String save(byte[] jpeg) {
        ContentResolver cr = getContentResolver();
        try {
            ContentValues v = new ContentValues();
            v.put(MediaStore.MediaColumns.DISPLAY_NAME, "IMG_camera2");
            v.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
            v.put(MediaStore.MediaColumns.RELATIVE_PATH, "DCIM/Camera");
            v.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri item = cr.insert(MediaStore.Images.Media.getContentUri(
                    MediaStore.VOLUME_EXTERNAL_PRIMARY), v);
            if (item == null) return "insert=null";
            try (OutputStream out = cr.openOutputStream(item)) {
                out.write(jpeg);
            }
            ContentValues done = new ContentValues();
            done.put(MediaStore.MediaColumns.IS_PENDING, 0);
            int updated = cr.update(item, done, null, null);
            byte[] back;
            try (InputStream in = cr.openInputStream(item)) {
                back = readAll(in);
            }
            String path = null;
            try (Cursor c = cr.query(item, new String[] {MediaStore.MediaColumns.DATA},
                    null, null)) {
                if (c != null && c.moveToFirst()) path = c.getString(0);
            }
            return "updated=" + updated + " path=" + path + " size=" + back.length
                    + " same=" + Arrays.equals(back, jpeg);
        } catch (Exception e) {
            Log.w(TAG, "save", e);
            return "threw " + e;
        }
    }
}
