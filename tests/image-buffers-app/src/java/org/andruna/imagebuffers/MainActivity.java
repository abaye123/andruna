package org.andruna.imagebuffers;

import android.app.Activity;
import android.content.res.AssetFileDescriptor;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorSpace;
import android.graphics.ImageFormat;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageReader;
import android.media.ImageWriter;
import android.media.MediaCodec;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaPlayer;
import android.media.PlaybackParams;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Parcel;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;

import java.io.Closeable;
import java.nio.ByteBuffer;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;

/**
 * HardwareBuffer, ImageReader and ImageWriter with every kind of producer:
 * a canvas in software and in hardware, OpenGL ES, a video decoder and an
 * ImageWriter; and the NDK's AImageReader (src/jni/imagebuffers.c). The
 * picture is always the same: four rectangles whose colors name the corners,
 * so that a turned or mirrored one is seen. Each step is one line of the
 * log; crates/andruna-sysd/tests/image_buffers_app.rs reads them.
 */
public class MainActivity extends Activity {
    static final int W = 64;
    static final int H = 48;
    static final long CPU = HardwareBuffer.USAGE_CPU_READ_OFTEN;
    static final long DRAWN = CPU | HardwareBuffer.USAGE_GPU_COLOR_OUTPUT
            | HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE;

    static void report(String s) {
        Log.w("ImageBuffers", "images: " + s);
    }

    private interface Step {
        Object run() throws Exception;
    }

    static void step(String name, Step s) {
        try {
            report(name + ": " + s.run());
        } catch (Throwable e) {
            Log.w("ImageBuffers", name, e);
            report(name + ": " + e);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            run();
            report("ready");
        }, "images").start();
    }

    // ---- the picture -----------------------------------------------------

    static void draw(Canvas c) {
        Paint p = new Paint();
        int[] colors = {Color.RED, Color.GREEN, Color.BLUE, Color.WHITE};
        for (int i = 0; i < 4; i++) {
            int x = i % 2 * W / 2;
            int y = i / 2 * H / 2;
            p.setColor(colors[i]);
            c.drawRect(x, y, x + W / 2, y + H / 2, p);
        }
    }

    static String name(int r, int g, int b) {
        int[][] of = {{255, 0, 0}, {0, 255, 0}, {0, 0, 255}, {255, 255, 255}};
        String[] names = {"red", "green", "blue", "white"};
        for (int i = 0; i < 4; i++) {
            if (Math.abs(r - of[i][0]) < 8 && Math.abs(g - of[i][1]) < 8
                    && Math.abs(b - of[i][2]) < 8) {
                return names[i];
            }
        }
        return "(" + r + " " + g + " " + b + ")";
    }

    /** The colors of the four corners, from the top left one on. */
    static String corners(Image image) {
        Image.Plane p = image.getPlanes()[0];
        ByteBuffer d = p.getBuffer();
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < 4; i++) {
            int x = W / 4 + i % 2 * W / 2;
            int y = H / 4 + i / 2 * H / 2;
            int at = y * p.getRowStride() + x * p.getPixelStride();
            s.append(i == 0 ? "" : " ").append(
                    name(d.get(at) & 255, d.get(at + 1) & 255, d.get(at + 2) & 255));
        }
        return s.toString();
    }

    static String corners(Bitmap b) {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < 4; i++) {
            int c = b.getPixel(W / 4 + i % 2 * W / 2, H / 4 + i / 2 * H / 2);
            s.append(i == 0 ? "" : " ").append(
                    name(Color.red(c), Color.green(c), Color.blue(c)));
        }
        return s.toString();
    }

    static ImageReader reader(long usage) {
        return ImageReader.newInstance(W, H, PixelFormat.RGBA_8888, 2, usage);
    }

    /** The next image, which a decoder or HWUI may still be drawing. */
    static Image next(ImageReader r) throws InterruptedException {
        for (int i = 0; i < 1000; i++) {
            Image image = r.acquireNextImage();
            if (image != null) return image;
            Thread.sleep(5);
        }
        throw new IllegalStateException("no image");
    }

    /** An image drawn with HWUI. */
    static Image drawn(ImageReader r) throws InterruptedException {
        Surface s = r.getSurface();
        Canvas c = s.lockHardwareCanvas();
        draw(c);
        s.unlockCanvasAndPost(c);
        return next(r);
    }

    // ---- the steps ---------------------------------------------------------

    void run() {
        step("buffer", MainActivity::buffer);
        step("parcel", MainActivity::parcel);
        step("canvas", () -> {
            try (Images r = new Images(CPU)) {
                Surface s = r.reader.getSurface();
                Canvas c = s.lockCanvas(null);
                draw(c);
                s.unlockCanvasAndPost(c);
                try (Image i = next(r.reader)) {
                    return corners(i);
                }
            }
        });
        step("hardware canvas", () -> {
            try (Images r = new Images(DRAWN); Image i = drawn(r.reader)) {
                return i.getWidth() + "x" + i.getHeight() + " " + corners(i);
            }
        });
        step("wrapped", MainActivity::wrapped);
        step("hardware bitmap", () -> {
            Bitmap soft = Bitmap.createBitmap(W, H, Bitmap.Config.ARGB_8888);
            draw(new Canvas(soft));
            Bitmap hard = soft.copy(Bitmap.Config.HARDWARE, false);
            try (HardwareBuffer b = hard.getHardwareBuffer()) {
                return b.getWidth() + "x" + b.getHeight() + " format " + b.getFormat();
            }
        });
        step("writer", MainActivity::writer);
        step("yuv writer", MainActivity::yuvWriter);
        step("passed on", MainActivity::passedOn);
        step("limit", MainActivity::limit);
        step("latest", MainActivity::latest);
        step("video in memory", () -> video(false));
        step("video in buffers", () -> video(true));
        step("player limits", this::playerLimits);
        step("player held up", this::playerHeldUp);
        step("load", () -> {
            System.loadLibrary("imagebuffers");
            return "ok";
        });
        step("opengl", () -> {
            try (Images r = new Images(DRAWN)) {
                String error = drawWithGl(r.reader.getSurface(), W, H, 1234567);
                if (error != null) return error;
                try (Image i = next(r.reader)) {
                    return corners(i) + " at " + i.getTimestamp();
                }
            }
        });
        step("sampled", () -> {
            try (Images r = new Images(DRAWN); Image i = drawn(r.reader);
                    HardwareBuffer b = i.getHardwareBuffer()) {
                return sample(b, W, H);
            }
        });
        step("ndk buffer", () -> {
            try (HardwareBuffer b = HardwareBuffer.create(W, H, HardwareBuffer.RGBA_8888, 1, CPU)) {
                HardwareBuffer same = same(b);
                return described(b) + (same.getId() == b.getId() ? " same" : " another");
            }
        });
        step("ndk planes", MainActivity::planes);
        step("ndk reader", () -> ndkReader(W, H));
    }

    /** An ImageReader that closes with its block. */
    static final class Images implements Closeable {
        final ImageReader reader;

        Images(long usage) {
            reader = reader(usage);
        }

        @Override
        public void close() {
            reader.close();
        }
    }

    static String buffer() {
        HardwareBuffer b = HardwareBuffer.create(W, H, HardwareBuffer.RGBA_8888, 1,
                CPU | HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE);
        String s = b.getWidth() + "x" + b.getHeight() + " format " + b.getFormat() + " layers "
                + b.getLayers() + " usage " + Long.toHexString(b.getUsage()) + " closed "
                + b.isClosed();
        b.close();
        s += " " + b.isClosed();
        try {
            b.getWidth();
        } catch (IllegalStateException e) {
            s += " IllegalStateException";
        }
        return s + ", yuv " + HardwareBuffer.isSupported(W, H, HardwareBuffer.YCBCR_420_888, 1, CPU)
                + ", yuv for the GPU " + HardwareBuffer.isSupported(W, H, HardwareBuffer.YCBCR_420_888,
                        1, CPU | HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE)
                + ", protected " + HardwareBuffer.isSupported(W, H, HardwareBuffer.RGBA_8888, 1,
                        HardwareBuffer.USAGE_PROTECTED_CONTENT);
    }

    static String parcel() {
        try (HardwareBuffer b = HardwareBuffer.create(W, H, HardwareBuffer.RGB_565, 1, CPU)) {
            Parcel p = Parcel.obtain();
            b.writeToParcel(p, 0);
            p.setDataPosition(0);
            try (HardwareBuffer c = HardwareBuffer.CREATOR.createFromParcel(p)) {
                return c.getWidth() + "x" + c.getHeight() + " format " + c.getFormat()
                        + (c.getId() == b.getId() ? " same" : " another");
            } finally {
                p.recycle();
            }
        }
    }

    /** An image as a Bitmap: copied into memory, and drawn with HWUI. */
    static String wrapped() throws Exception {
        try (Images from = new Images(DRAWN); Images to = new Images(DRAWN);
                Image i = drawn(from.reader); HardwareBuffer b = i.getHardwareBuffer()) {
            Bitmap w = Bitmap.wrapHardwareBuffer(b, ColorSpace.get(ColorSpace.Named.SRGB));
            String copied = corners(w.copy(Bitmap.Config.ARGB_8888, false));
            Surface s = to.reader.getSurface();
            Canvas c = s.lockHardwareCanvas();
            c.drawBitmap(w, 0, 0, null);
            s.unlockCanvasAndPost(c);
            try (Image d = next(to.reader)) {
                return copied + ", drawn " + corners(d);
            }
        }
    }

    static String writer() throws Exception {
        try (Images r = new Images(CPU);
                ImageWriter w = ImageWriter.newInstance(r.reader.getSurface(), 2)) {
            Image in = w.dequeueInputImage();
            Image.Plane p = in.getPlanes()[0];
            ByteBuffer d = p.getBuffer();
            int[] colors = {0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff};  // ABGR
            d.order(java.nio.ByteOrder.LITTLE_ENDIAN);
            for (int y = 0; y < H; y++) {
                for (int x = 0; x < W; x++) {
                    d.putInt(y * p.getRowStride() + x * p.getPixelStride(),
                            colors[y / (H / 2) * 2 + x / (W / 2)]);
                }
            }
            in.setTimestamp(77);
            w.queueInputImage(in);
            try (Image i = next(r.reader)) {
                return corners(i) + " at " + i.getTimestamp();
            }
        }
    }

    static int yuv(int plane, int x, int y) {
        return 16 + (plane * 70 + x * 3 + y * 2) % 200;
    }

    static String yuvWriter() throws Exception {
        ImageReader r = ImageReader.newInstance(W, H, ImageFormat.YUV_420_888, 2);
        try (ImageWriter w = ImageWriter.newInstance(r.getSurface(), 2)) {
            Image in = w.dequeueInputImage();
            for (int k = 0; k < 3; k++) {
                Image.Plane p = in.getPlanes()[k];
                int half = k == 0 ? 1 : 2;
                for (int y = 0; y < H / half; y++) {
                    for (int x = 0; x < W / half; x++) {
                        p.getBuffer().put(y * p.getRowStride() + x * p.getPixelStride(),
                                (byte) yuv(k, x, y));
                    }
                }
            }
            w.queueInputImage(in);
            int wrong = 0;
            try (Image i = next(r)) {
                Image.Plane[] planes = i.getPlanes();
                for (int k = 0; k < 3; k++) {
                    int half = k == 0 ? 1 : 2;
                    for (int y = 0; y < H / half; y++) {
                        for (int x = 0; x < W / half; x++) {
                            int v = planes[k].getBuffer().get(y * planes[k].getRowStride()
                                    + x * planes[k].getPixelStride()) & 255;
                            if (v != yuv(k, x, y)) wrong++;
                        }
                    }
                }
                return "format " + i.getFormat() + " planes " + planes.length + " wrong " + wrong;
            }
        } finally {
            r.close();
        }
    }

    /** An image of one reader queued into another without a copy. */
    static String passedOn() throws Exception {
        try (Images from = new Images(DRAWN); Images to = new Images(DRAWN);
                ImageWriter w = ImageWriter.newInstance(to.reader.getSurface(), 2)) {
            Image i = drawn(from.reader);
            long id;
            try (HardwareBuffer b = i.getHardwareBuffer()) {
                id = b.getId();
            }
            w.queueInputImage(i);
            try (Image o = next(to.reader); HardwareBuffer b = o.getHardwareBuffer()) {
                return corners(o) + (b.getId() == id ? " same" : " another");
            }
        }
    }

    /** At most two images at a time; the next one after one is closed. */
    static String limit() throws Exception {
        try (Images r = new Images(DRAWN)) {
            Image a = drawn(r.reader);
            Image b = drawn(r.reader);
            Surface s = r.reader.getSurface();
            Canvas c = s.lockHardwareCanvas();
            draw(c);
            s.unlockCanvasAndPost(c);
            String result;
            try {
                r.reader.acquireNextImage();
                result = "a third image";
            } catch (IllegalStateException e) {
                result = "IllegalStateException";
            }
            a.close();
            try (Image next = next(r.reader)) {
                result += ", then " + corners(next);
            }
            b.close();
            return result;
        }
    }

    /** The listener is called for each image, and older ones are skipped. */
    static String latest() throws Exception {
        HandlerThread t = new HandlerThread("listener");
        t.start();
        ImageReader r = ImageReader.newInstance(W, H, PixelFormat.RGBA_8888, 3, CPU);
        try (ImageWriter w = ImageWriter.newInstance(r.getSurface(), 3)) {
            Semaphore called = new Semaphore(0);
            r.setOnImageAvailableListener(x -> called.release(), new Handler(t.getLooper()));
            for (int i = 1; i <= 2; i++) {
                Image in = w.dequeueInputImage();
                in.setTimestamp(i);
                w.queueInputImage(in);
            }
            boolean both = called.tryAcquire(2, 10, TimeUnit.SECONDS);
            try (Image i = r.acquireLatestImage()) {
                return "listener " + both + ", image " + i.getTimestamp() + ", then "
                        + r.acquireNextImage();
            }
        } finally {
            r.close();
            t.quit();
        }
    }

    /**
     * Decodes the clip, whose frame i is a flat gray of luma
     * 16 + (30 + 6 i) * 219 / 255, into an ImageReader: for YUV_420_888,
     * whose planes are read, or an opaque one, whose buffers are drawn as
     * Bitmaps with HWUI.
     */
    String video(boolean opaque) throws Exception {
        MediaExtractor ex = new MediaExtractor();
        try (AssetFileDescriptor fd = getAssets().openFd("clip.mp4")) {
            ex.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
        }
        MediaFormat format = null;
        for (int i = 0; i < ex.getTrackCount() && format == null; i++) {
            MediaFormat f = ex.getTrackFormat(i);
            if (f.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                ex.selectTrack(i);
                format = f;
            }
        }
        ImageReader r = opaque
                ? ImageReader.newInstance(160, 120, ImageFormat.PRIVATE, 2,
                        HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE)
                : ImageReader.newInstance(160, 120, ImageFormat.YUV_420_888, 2);
        MediaCodec codec = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
        codec.configure(format, r.getSurface(), null, 0);
        codec.start();
        int frames = 0;
        int off = 0;
        int late = 0;
        int size = 0;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        try (Images shown = new Images(DRAWN)) {
            boolean fed = false;
            while (true) {
                int in = fed ? -1 : codec.dequeueInputBuffer(10000);
                if (in >= 0) {
                    int n = ex.readSampleData(codec.getInputBuffer(in), 0);
                    fed = n < 0;
                    codec.queueInputBuffer(in, 0, Math.max(n, 0), Math.max(ex.getSampleTime(), 0),
                            fed ? MediaCodec.BUFFER_FLAG_END_OF_STREAM : 0);
                    ex.advance();
                }
                int out = codec.dequeueOutputBuffer(info, 10000);
                if (out < 0) continue;
                boolean picture = info.size > 0;
                codec.releaseOutputBuffer(out, picture);
                if (picture) {
                    try (Image i = next(r)) {
                        int gray = 30 + 6 * frames;
                        int want = opaque ? gray : 16 + gray * 219 / 255;
                        int got = opaque ? drawnGray(i, shown.reader) : i.getPlanes()[0].getBuffer()
                                .get(60 * i.getPlanes()[0].getRowStride() + 80) & 255;
                        off = Math.max(off, Math.abs(got - want));
                        if (i.getTimestamp() != info.presentationTimeUs * 1000) late++;
                        if (i.getWidth() == 160 && i.getHeight() == 120) size++;
                    }
                    frames++;
                }
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) break;
            }
        } finally {
            codec.release();
            r.close();
            ex.release();
        }
        return frames + " frames, of the size " + size + ", at another time " + late
                + (off <= 6 ? ", gray" : ", off by " + off);
    }

    /** A MediaPlayer of the clip, which has no sound. */
    MediaPlayer player() throws Exception {
        MediaPlayer p = new MediaPlayer();
        try (AssetFileDescriptor fd = getAssets().openFd("clip.mp4")) {
            p.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
        }
        return p;
    }

    /** What the player answers to rates that no sound output has checked. */
    static String limits(MediaPlayer p) {
        PlaybackParams[] wrong = {
            new PlaybackParams().setSpeed(100f),
            new PlaybackParams().setSpeed(0.001f),
            new PlaybackParams().setPitch(0.001f),
            new PlaybackParams().setPitch(300f),
        };
        int refused = 0;
        for (PlaybackParams params : wrong) {
            try {
                p.setPlaybackParams(params);
            } catch (IllegalArgumentException e) {
                refused++;
            }
        }
        p.setPlaybackParams(new PlaybackParams().setPitch(1.5f));
        return "refused " + refused + " of " + wrong.length + " pitch "
                + p.getPlaybackParams().getPitch();
    }

    /** Before the player is prepared, and after it for a video without sound. */
    String playerLimits() throws Exception {
        MediaPlayer p = player();
        try {
            String s = limits(p);
            p.prepare();
            return s + ", prepared " + limits(p) + " playing " + p.isPlaying();
        } finally {
            p.release();
        }
    }

    /**
     * Plays into a reader whose images the app keeps: the pictures without
     * room are left out, and the player neither takes longer nor keeps the
     * app waiting for its answers.
     */
    String playerHeldUp() throws Exception {
        ImageReader r = ImageReader.newInstance(160, 120, ImageFormat.YUV_420_888, 2);
        MediaPlayer p = player();
        try {
            p.setSurface(r.getSurface());
            p.prepare();
            CountDownLatch completed = new CountDownLatch(1);
            p.setOnCompletionListener(x -> completed.countDown());
            long from = SystemClock.uptimeMillis();
            p.start();
            long waited = 0;
            try (Image a = next(r); Image b = next(r)) {
                while (!completed.await(10, TimeUnit.MILLISECONDS)) {
                    long at = SystemClock.uptimeMillis();
                    if (at - from > 20000) return "never completes";
                    p.getCurrentPosition();
                    waited += SystemClock.uptimeMillis() - at;
                }
            }
            long took = SystemClock.uptimeMillis() - from;
            Log.w("ImageBuffers", "waited " + waited + " of " + took + " ms for the player");
            // A busy PC may be slow at times.
            return "completes, " + (waited * 4 <= took ? "answers at once"
                    : "answered after " + waited + " of " + took + " ms");
        } finally {
            p.release();
            r.close();
        }
    }

    static int drawnGray(Image image, ImageReader to) throws Exception {
        try (HardwareBuffer b = image.getHardwareBuffer()) {
            Bitmap w = Bitmap.wrapHardwareBuffer(b, ColorSpace.get(ColorSpace.Named.SRGB));
            Surface s = to.getSurface();
            Canvas c = s.lockHardwareCanvas();
            c.drawBitmap(w, 0, 0, null);
            s.unlockCanvasAndPost(c);
        }
        try (Image d = next(to)) {
            Image.Plane p = d.getPlanes()[0];
            return p.getBuffer().get(H / 2 * p.getRowStride() + W / 2 * p.getPixelStride()) & 255;
        }
    }

    // ---- src/jni/imagebuffers.c --------------------------------------------

    /** Draws the picture with OpenGL ES at `time`; null, or what failed. */
    static native String drawWithGl(Surface s, int w, int h, long time);

    /** The corners of a texture made of the buffer. */
    static native String sample(HardwareBuffer b, int w, int h);

    static native String described(HardwareBuffer b);

    /** The object of the buffer's AHardwareBuffer. */
    static native HardwareBuffer same(HardwareBuffer b);

    static native String planes();

    /** An AImageReader drawn into with OpenGL ES. */
    static native String ndkReader(int w, int h);
}
