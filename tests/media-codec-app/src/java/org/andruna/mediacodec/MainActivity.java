package org.andruna.mediacodec;

import android.app.Activity;
import android.content.res.AssetFileDescriptor;
import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.SurfaceTexture;
import android.media.MediaCodecList;
import android.media.MediaDataSource;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaMuxer;
import android.media.MediaPlayer;
import android.media.MediaRecorder;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLExt;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;

/**
 * MediaCodec, MediaExtractor, MediaCodecList and MediaPlayer (ADR 0150) on
 * assets/clip.mp4: 30 H.264 frames at 30 fps, 160x120, frame i a flat gray
 * whose luma is 16 + (30 + 6 i) * 219 / 255, and an AAC 1000 Hz tone, made
 * by `andruna-audio clip` with Windows' encoders. On start it reports:
 *
 * <ol>
 *   <li>the decoders MediaCodecList lists;</li>
 *   <li>the extractor's tracks;</li>
 *   <li>the video track decoded in synchronous mode to ByteBuffers: the
 *       frames, their times and how far each frame's luma is from its
 *       level;</li>
 *   <li>the audio track decoded in callback mode: the samples, the rate and
 *       the tone's frequency;</li>
 *   <li>the video track decoded to a SurfaceTexture's Surface: each frame
 *       is drawn with OpenGL ES to a pbuffer and its center pixel read
 *       back, so the test checks the frames that arrive and their gray;</li>
 *   <li>the extractor on a MediaDataSource, against the file descriptor;</li>
 *   <li>createDecoderByType for a type no decoder has;</li>
 *   <li>an H.264 encoder (ADR 0258) fed through getInputImage, its stream
 *       decoded and read through getOutputImage, and what an encoder
 *       refuses;</li>
 *   <li>that stream in a file of MediaMuxer, read by the extractor;</li>
 *   <li>an encoder's input surface, drawn with OpenGL ES at given times,
 *       and a persistent one, drawn with a Canvas;</li>
 *   <li>MediaRecorder's surface (a video without sound), with a pause;</li>
 *   <li>the clip on a MediaPlayer (no Surface): duration, video size, the
 *       time to completion, seekTo after the end and playing from there,
 *       then looping (no completion while it loops, one after looping is
 *       turned off); and the clip on a MediaPlayer from a
 *       MediaDataSource;</li>
 *   <li>what a MediaPlayer answers before it is prepared, while it prepares
 *       from a source that does not answer yet, and once it is
 *       released;</li>
 *   <li>one MediaPlayer after the other (setNextMediaPlayer).</li>
 * </ol>
 *
 * Each report is logged at warning level (which sysd keeps), prefixed
 * "mc: "; crates/andruna-sysd/tests/media_codec_app.rs reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "MediaCodecApp";
    static final long TIMEOUT_US = 10000;

    static void report(String s) {
        Log.w(TAG, "mc: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                run();
                report("done");
            } catch (Throwable e) {
                Log.w(TAG, "mc: failed " + e, e);
            }
            finish();
        }, "media-test").start();
    }

    void run() throws Exception {
        listCodecs();
        MediaExtractor ex = open();
        int video = -1, audio = -1;
        StringBuilder tracks = new StringBuilder();
        for (int i = 0; i < ex.getTrackCount(); i++) {
            String mime = ex.getTrackFormat(i).getString(MediaFormat.KEY_MIME);
            tracks.append(' ').append(mime);
            if (mime.startsWith("video/") && video < 0) video = i;
            if (mime.startsWith("audio/") && audio < 0) audio = i;
        }
        report("tracks " + ex.getTrackCount() + tracks);
        ex.release();
        decodeVideo(video);
        decodeAudio(audio);
        surfaceDecode(video);
        extractorFromDataSource();
        unknownType();
        encodeVideo();
        encodeSurface(false);
        encodeSurface(true);
        record();
        releases(video);
        player(false);
        player(true);
        playerStates();
        playerNext();
    }

    MediaExtractor open() throws IOException {
        MediaExtractor ex = new MediaExtractor();
        try (AssetFileDescriptor fd = getAssets().openFd("clip.mp4")) {
            ex.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
        }
        return ex;
    }

    void listCodecs() {
        MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
        List<String> types = new ArrayList<>();
        StringBuilder encoders = new StringBuilder();
        for (MediaCodecInfo info : list.getCodecInfos()) {
            if (info.isEncoder()) {
                encoders.append(' ').append(info.getSupportedTypes()[0]);
                continue;
            }
            for (String t : info.getSupportedTypes()) types.add(t);
        }
        report("decoders " + types.size() + " avc "
                + types.contains("video/avc") + " aac " + types.contains("audio/mp4a-latm"));
        MediaFormat f = MediaFormat.createVideoFormat("video/avc", 160, 120);
        report("find avc " + (list.findDecoderForFormat(f) != null));
        report("encoders" + encoders);
        report("find encoder " + list.findEncoderForFormat(f) + " "
                + list.findEncoderForFormat(MediaFormat.createAudioFormat("audio/mp4a-latm", 16000, 1)));
    }

    /** Synchronous mode, ByteBuffer output. */
    void decodeVideo(int track) throws Exception {
        MediaExtractor ex = open();
        ex.selectTrack(track);
        MediaFormat format = ex.getTrackFormat(track);
        MediaCodec c = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
        c.configure(format, null, null, 0);
        c.start();
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        boolean inputDone = false;
        int frames = 0, formatChanges = 0;
        long first = -1, last = -1;
        boolean timesOk = true;
        double worst = 0;
        int stride = 160, sliceHeight = 120, width = 160, height = 120;
        long end = SystemClock.uptimeMillis() + 20000;
        while (SystemClock.uptimeMillis() < end) {
            if (!inputDone) {
                int in = c.dequeueInputBuffer(TIMEOUT_US);
                if (in >= 0) {
                    ByteBuffer b = c.getInputBuffer(in);
                    int n = ex.readSampleData(b, 0);
                    if (n < 0) {
                        c.queueInputBuffer(in, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                        inputDone = true;
                    } else {
                        c.queueInputBuffer(in, 0, n, ex.getSampleTime(), 0);
                        ex.advance();
                    }
                }
            }
            int out = c.dequeueOutputBuffer(info, TIMEOUT_US);
            if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                MediaFormat f = c.getOutputFormat();
                formatChanges++;
                width = f.getInteger(MediaFormat.KEY_WIDTH);
                height = f.getInteger(MediaFormat.KEY_HEIGHT);
                stride = f.containsKey(MediaFormat.KEY_STRIDE) ? f.getInteger(MediaFormat.KEY_STRIDE) : width;
                sliceHeight = f.containsKey(MediaFormat.KEY_SLICE_HEIGHT)
                        ? f.getInteger(MediaFormat.KEY_SLICE_HEIGHT) : height;
                report("video format " + width + "x" + height + " stride " + stride + " slice "
                        + sliceHeight + " color " + f.getInteger(MediaFormat.KEY_COLOR_FORMAT));
            } else if (out >= 0) {
                if (info.size > 0) {
                    ByteBuffer b = c.getOutputBuffer(out);
                    long expected = frames * 1000000L / 30;
                    if (Math.abs(info.presentationTimeUs - expected) > 1000) timesOk = false;
                    if (first < 0) first = info.presentationTimeUs;
                    last = info.presentationTimeUs;
                    int y = b.get(info.offset + (height / 2) * stride + width / 2) & 0xff;
                    double want = 16.0 + (30 + (frames % 30) * 6) * 219.0 / 255.0;
                    worst = Math.max(worst, Math.abs(y - want));
                    frames++;
                }
                c.releaseOutputBuffer(out, false);
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) break;
            }
        }
        c.stop();
        // A stopped codec is configured and started again.
        c.configure(format, null, null, 0);
        c.start();
        report("codec again " + (c.dequeueInputBuffer(1000000) >= 0));
        c.stop();
        c.release();
        ex.release();
        report("video frames " + frames + " first " + first + " last " + last + " times "
                + (timesOk ? "ok" : "wrong") + " luma error " + Math.round(worst) + " format changes "
                + formatChanges);
    }

    /** Callback mode on a handler thread. */
    void decodeAudio(int track) throws Exception {
        MediaExtractor ex = open();
        ex.selectTrack(track);
        MediaFormat format = ex.getTrackFormat(track);
        MediaCodec c = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
        HandlerThread ht = new HandlerThread("codec-callbacks");
        ht.start();
        CountDownLatch done = new CountDownLatch(1);
        final int[] rate = {0}, channels = {0};
        final long[] samples = {0}, crossings = {0}, lastTime = {-1};
        final short[] prev = {0};
        final boolean[] timesOk = {true};
        c.setCallback(new MediaCodec.Callback() {
            @Override
            public void onInputBufferAvailable(MediaCodec codec, int index) {
                if (done.getCount() == 0) return;
                ByteBuffer b = codec.getInputBuffer(index);
                int n = ex.readSampleData(b, 0);
                if (n < 0) {
                    codec.queueInputBuffer(index, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                } else {
                    codec.queueInputBuffer(index, 0, n, ex.getSampleTime(), 0);
                    ex.advance();
                }
            }

            @Override
            public void onOutputBufferAvailable(MediaCodec codec, int index, MediaCodec.BufferInfo info) {
                ByteBuffer b = codec.getOutputBuffer(index);
                if (info.size > 0 && channels[0] > 0) {
                    if (info.presentationTimeUs <= lastTime[0]) timesOk[0] = false;
                    lastTime[0] = info.presentationTimeUs;
                    b.order(ByteOrder.LITTLE_ENDIAN);
                    int n = info.size / 2 / channels[0];
                    for (int i = 0; i < n; i++) {
                        short s = b.getShort(info.offset + i * 2 * channels[0]);
                        if (prev[0] < 0 && s >= 0) crossings[0]++;
                        prev[0] = s;
                    }
                    samples[0] += n;
                }
                codec.releaseOutputBuffer(index, false);
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) done.countDown();
            }

            @Override
            public void onError(MediaCodec codec, MediaCodec.CodecException e) {
                report("audio error " + e);
                done.countDown();
            }

            @Override
            public void onOutputFormatChanged(MediaCodec codec, MediaFormat f) {
                rate[0] = f.getInteger(MediaFormat.KEY_SAMPLE_RATE);
                channels[0] = f.getInteger(MediaFormat.KEY_CHANNEL_COUNT);
            }
        }, new Handler(ht.getLooper()));
        c.configure(format, null, null, 0);
        c.start();
        boolean finished = done.await(20, TimeUnit.SECONDS);
        // Stopped on the callbacks' thread, so no callback runs meanwhile.
        CountDownLatch released = new CountDownLatch(1);
        new Handler(ht.getLooper()).post(() -> {
            c.stop();
            c.release();
            released.countDown();
        });
        released.await(10, TimeUnit.SECONDS);
        ht.quitSafely();
        ex.release();
        long hz = rate[0] > 0 && samples[0] > 0 ? crossings[0] * rate[0] / samples[0] : 0;
        report("audio " + (finished ? "ended" : "timed out") + " rate " + rate[0] + " channels "
                + channels[0] + " samples " + samples[0] + " hz " + hz + " times "
                + (timesOk[0] ? "ok" : "wrong"));
    }

    void unknownType() {
        try {
            MediaCodec c = MediaCodec.createDecoderByType("video/x-andruna-none");
            c.release();
            report("unknown type created");
        } catch (IllegalArgumentException e) {
            report("unknown type IllegalArgumentException");
        } catch (IOException e) {
            report("unknown type IOException");
        }
    }

    static MediaFormat encoderFormat(int width) {
        MediaFormat f = MediaFormat.createVideoFormat("video/avc", width, 120);
        f.setInteger(MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible);
        f.setInteger(MediaFormat.KEY_BIT_RATE, 1000000);
        f.setInteger(MediaFormat.KEY_FRAME_RATE, 30);
        f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10);
        return f;
    }

    static String refusal(MediaFormat f, int flags) throws IOException {
        MediaCodec c = MediaCodec.createEncoderByType("video/avc");
        try {
            c.configure(f, null, null, flags);
            return "none";
        } catch (IllegalArgumentException | IllegalStateException e) {
            return e.getClass().getSimpleName();
        } finally {
            c.release();
        }
    }

    /** Fills a plane of an Image with one value, through its strides. */
    static void fill(Image.Plane p, int w, int h, int v) {
        ByteBuffer b = p.getBuffer();
        for (int y = 0; y < h; y++) {
            for (int x = 0; x < w; x++) {
                b.put(y * p.getRowStride() + x * p.getPixelStride(), (byte) v);
            }
        }
    }

    static int at(Image.Plane p, int x, int y) {
        return p.getBuffer().get(y * p.getRowStride() + x * p.getPixelStride()) & 0xff;
    }

    /** Frame i of the encoder's input: flat Y, U and V. */
    static int[] colors(int i) {
        return new int[] {40 + i * 5, 90 + i, 170 - i};
    }

    void encodeVideo() throws Exception {
        report("encoder refuses " + refusal(encoderFormat(160), 0) + " "
                + refusal(encoderFormat(161), MediaCodec.CONFIGURE_FLAG_ENCODE));
        MediaCodec enc = MediaCodec.createEncoderByType("video/avc");
        enc.configure(encoderFormat(160), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        enc.start();
        MediaCodec dec = null;
        MediaFormat stream = null;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        int in = 0, configs = 0, back = 0, worst = 0;
        StringBuilder keys = new StringBuilder();
        boolean encoded = false, decoded = false, timesOk = true;
        ArrayList<byte[]> units = new ArrayList<>();
        ArrayList<Long> times = new ArrayList<>();
        long end = SystemClock.uptimeMillis() + 20000;
        while (!encoded && SystemClock.uptimeMillis() < end) {
            int i = in <= 30 ? enc.dequeueInputBuffer(TIMEOUT_US) : -1;
            if (i >= 0 && in == 30) {
                enc.queueInputBuffer(i, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                in++;
            } else if (i >= 0) {
                Image image = enc.getInputImage(i);
                int[] c = colors(in);
                Image.Plane[] p = image.getPlanes();
                fill(p[0], 160, 120, c[0]);
                fill(p[1], 80, 60, c[1]);
                fill(p[2], 80, 60, c[2]);
                if (in == 20) {
                    Bundle b = new Bundle();
                    b.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                    enc.setParameters(b);
                }
                enc.queueInputBuffer(i, 0, 160 * 120 * 3 / 2, in * 1000000L / 30, 0);
                in++;
            }
            int out = enc.dequeueOutputBuffer(info, TIMEOUT_US);
            if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                stream = enc.getOutputFormat();
                dec = MediaCodec.createDecoderByType("video/avc");
                dec.configure(stream, null, null, 0);
                dec.start();
            } else if (out >= 0) {
                if ((info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                    configs++;
                } else if (info.size > 0) {
                    byte[] u = new byte[info.size];
                    enc.getOutputBuffer(out).get(u);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0) {
                        keys.append(' ').append(units.size());
                    }
                    units.add(u);
                    times.add(info.presentationTimeUs);
                }
                enc.releaseOutputBuffer(out, false);
                encoded = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
            }
        }
        enc.stop();
        enc.release();
        report("encoded " + units.size() + " configs " + configs + " keys" + keys
                + (encoded ? " ended" : " timed out"));
        if (dec == null) return;
        mux(stream, units, times);
        int next = 0;
        while (!decoded && SystemClock.uptimeMillis() < end) {
            int i = next <= units.size() ? dec.dequeueInputBuffer(TIMEOUT_US) : -1;
            if (i >= 0 && next == units.size()) {
                dec.queueInputBuffer(i, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                next++;
            } else if (i >= 0) {
                dec.getInputBuffer(i).put(units.get(next));
                dec.queueInputBuffer(i, 0, units.get(next).length, times.get(next), 0);
                next++;
            }
            int out = dec.dequeueOutputBuffer(info, TIMEOUT_US);
            if (out < 0) continue;
            if (info.size > 0) {
                try (Image image = dec.getOutputImage(out)) {
                    if (image.getTimestamp() != back * 1000000L / 30 * 1000) timesOk = false;
                    Image.Plane[] p = image.getPlanes();
                    int[] want = colors(back);
                    for (int k = 0; k < 3; k++) {
                        int d = k == 0 ? 1 : 2;
                        worst = Math.max(worst, Math.abs(at(p[k], 80 / d, 60 / d) - want[k]));
                        worst = Math.max(worst, Math.abs(at(p[k], 159 / d, 119 / d) - want[k]));
                    }
                }
                back++;
            }
            dec.releaseOutputBuffer(out, false);
            decoded = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
        }
        dec.release();
        report("decoded again " + back + " times " + (timesOk ? "ok" : "wrong") + " color error "
                + (worst <= 4 ? "ok" : String.valueOf(worst)));
    }

    static String thrown(java.util.concurrent.Callable<?> c) {
        try {
            c.call();
            return "nothing";
        } catch (Exception e) {
            return e.getClass().getSimpleName();
        }
    }

    /** The extractor may put the parameter sets before a key frame. */
    static boolean endsWith(byte[] all, byte[] end) {
        return all.length >= end.length && java.util.Arrays.equals(end,
                java.util.Arrays.copyOfRange(all, all.length - end.length, all.length));
    }

    /** The encoded stream in an MP4 file, from direct and array buffers. */
    void mux(MediaFormat f, List<byte[]> units, List<Long> times) throws Exception {
        File file = new File(getCacheDir(), "muxed.mp4");
        MediaMuxer m = new MediaMuxer(file.getPath(), MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4);
        MediaFormat opus = MediaFormat.createAudioFormat("audio/opus", 48000, 2);
        report("muxer refuses " + thrown(() -> m.addTrack(opus)) + " "
                + thrown(() -> new MediaMuxer(new File(getCacheDir(), "x.webm").getPath(),
                        MediaMuxer.OutputFormat.MUXER_OUTPUT_WEBM)));
        int track = m.addTrack(f);
        m.setOrientationHint(270);
        m.setLocation(31.7683f, 35.2137f);
        m.start();
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        for (int i = 0; i < units.size(); i++) {
            byte[] u = units.get(i);
            // At offset 3, which the muxer must respect.
            ByteBuffer b = i % 2 == 0 ? ByteBuffer.allocateDirect(u.length + 3)
                    : ByteBuffer.allocate(u.length + 3);
            b.position(3);
            b.put(u);
            info.set(3, u.length, times.get(i),
                    i == 0 || i == 20 ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
            m.writeSampleData(track, b, info);
        }
        m.stop();
        m.release();
        MediaExtractor ex = new MediaExtractor();
        try (FileInputStream in = new FileInputStream(file)) {
            ex.setDataSource(in.getFD());
        }
        MediaFormat back = ex.getTrackFormat(0);
        ex.selectTrack(0);
        ByteBuffer b = ByteBuffer.allocate(1 << 20);
        int n = 0;
        boolean same = true;
        StringBuilder keys = new StringBuilder();
        for (int size; (size = ex.readSampleData(b, 0)) >= 0; n++, ex.advance()) {
            byte[] got = new byte[size];
            b.position(0);
            b.get(got);
            b.clear();
            same &= n < units.size() && endsWith(got, units.get(n))
                    && Math.abs(ex.getSampleTime() - times.get(n)) <= 100;
            if ((ex.getSampleFlags() & MediaExtractor.SAMPLE_FLAG_SYNC) != 0) {
                keys.append(' ').append(n);
            }
        }
        ex.release();
        report("muxed " + n + " " + (same ? "same" : "different") + " rotation "
                + back.getInteger(MediaFormat.KEY_ROTATION) + " keys" + keys);
    }

    static void clear(int x, int y, int w, int h, float r, float g, float b) {
        GLES20.glScissor(x, y, w, h);
        GLES20.glClearColor(r, g, b, 1);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
    }

    static final int FRAMES = 15;

    /** 40 ms apart, as a recorder gives them to EGL. */
    static long surfaceTime(int i) {
        return 7_000_000L + i * 40_000L;
    }

    static int gray(int i) {
        return 40 + 10 * i;
    }

    /** Top left gray(i), top right red, below blue. */
    String drawGl(Surface s, long start) {
        EGLDisplay d = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] v = new int[2];
        EGL14.eglInitialize(d, v, 0, v, 1);
        // As recorders ask for it.
        int[] attrs = {EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_ALPHA_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                EGLExt.EGL_RECORDABLE_ANDROID, 1, EGL14.EGL_NONE};
        EGLConfig[] cfg = new EGLConfig[1];
        int[] n = new int[1];
        if (!EGL14.eglChooseConfig(d, attrs, 0, cfg, 0, 1, n, 0) || n[0] == 0) return "no config";
        EGLContext ctx = EGL14.eglCreateContext(d, cfg[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        EGLSurface w = EGL14.eglCreateWindowSurface(d, cfg[0], s, new int[] {EGL14.EGL_NONE}, 0);
        if (!EGL14.eglMakeCurrent(d, w, w, ctx)) return "no surface";
        boolean ok = true;
        GLES20.glEnable(GLES20.GL_SCISSOR_TEST);
        for (int i = 0; i < FRAMES; i++) {
            clear(0, 0, 160, 60, 0, 0, 1);
            clear(80, 60, 80, 60, 1, 0, 0);
            float g = gray(i) / 255f;
            clear(0, 60, 80, 60, g, g, g);
            ok &= EGLExt.eglPresentationTimeANDROID(d, w, (start + i * 40_000L) * 1000);
            ok &= EGL14.eglSwapBuffers(d, w);
        }
        EGL14.eglMakeCurrent(d, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
        EGL14.eglDestroySurface(d, w);
        EGL14.eglDestroyContext(d, ctx);
        return ok ? "ok" : "failed";
    }

    static void rect(Canvas c, int l, int t, int r, int b, int color) {
        Paint p = new Paint();
        p.setColor(color);
        c.drawRect(l, t, r, b, p);
    }

    String drawCanvas(Surface s) throws Exception {
        for (int i = 0; i < FRAMES; i++) {
            Canvas c = s.lockCanvas(null);
            if (c.getWidth() != 160 || c.getHeight() != 120) return "size " + c.getWidth();
            rect(c, 0, 60, 160, 120, Color.BLUE);
            rect(c, 80, 0, 160, 60, Color.RED);
            rect(c, 0, 0, 80, 60, Color.rgb(gray(i), gray(i), gray(i)));
            s.unlockCanvasAndPost(c);
            Thread.sleep(5);
        }
        return "ok";
    }

    static int off(Image.Plane[] p, int x, int y, int... yuv) {
        int worst = 0;
        for (int k = 0; k < 3; k++) {
            int d = k == 0 ? 1 : 2;
            worst = Math.max(worst, Math.abs(at(p[k], x / d, y / d) - yuv[k]));
        }
        return worst;
    }

    static MediaRecorder recorder(File file) throws Exception {
        MediaRecorder r = new MediaRecorder();
        r.setVideoSource(MediaRecorder.VideoSource.SURFACE);
        r.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
        r.setVideoSize(160, 120);
        r.setVideoFrameRate(25);
        r.setVideoEncodingBitRate(1000000);
        r.setVideoEncoder(MediaRecorder.VideoEncoder.H264);
        r.setOrientationHint(90);
        r.setOutputFile(file.getPath());
        return r;
    }

    /** Another thread asks for the amplitude while the recorder goes. */
    static void releaseWhileRead(File file) throws Exception {
        MediaRecorder r = recorder(file);
        r.prepare();
        r.start();
        java.util.concurrent.CountDownLatch asked = new java.util.concurrent.CountDownLatch(1);
        Thread reader = new Thread(() -> {
            try {
                while (true) {
                    r.getMaxAmplitude();
                    asked.countDown();
                }
            } catch (IllegalStateException e) {
                // Stopped or released.
            }
        });
        reader.start();
        asked.await();
        try {
            r.stop();
        } catch (RuntimeException e) {
            // Nothing was drawn.
        }
        r.release();
        reader.join();
    }

    void record() throws Exception {
        File file = new File(getFilesDir(), "recorded.mp4");
        MediaRecorder r = recorder(file);
        String refused = thrown(r::getSurface);
        r.setCaptureRate(5);
        MediaRecorder lapse = r;
        refused += " " + thrown(() -> { lapse.prepare(); return null; });
        r.release();
        // Nothing drawn: no file, as stop says.
        r = recorder(file);
        r.prepare();
        r.start();
        MediaRecorder empty = r;
        refused += " " + thrown(() -> { empty.stop(); return null; });
        r.release();
        for (int i = 0; i < 10; i++) releaseWhileRead(file);

        r = recorder(file);
        r.prepare();
        Surface s = r.getSurface();
        r.start();
        String drawn = drawGl(s, System.nanoTime() / 1000);
        Thread.sleep(700);
        r.pause();
        drawn += " " + drawGl(s, System.nanoTime() / 1000);
        Thread.sleep(1000);
        r.resume();
        drawn += " " + drawGl(s, System.nanoTime() / 1000);
        r.stop();
        r.release();
        s.release();

        MediaExtractor ex = new MediaExtractor();
        ex.setDataSource(file.getPath());
        MediaFormat f = ex.getTrackFormat(0);
        ex.selectTrack(0);
        List<Long> times = new ArrayList<>();
        while (ex.getSampleTime() >= 0) {
            times.add(ex.getSampleTime());
            ex.advance();
        }
        long gap = 0;
        for (int i = 1; i < times.size(); i++) gap = Math.max(gap, times.get(i) - times.get(i - 1));
        report("recorded " + times.size() + " tracks " + ex.getTrackCount() + " drawn " + drawn
                + " rotation " + f.getInteger("rotation-degrees") + " size "
                + f.getInteger(MediaFormat.KEY_WIDTH) + "x" + f.getInteger(MediaFormat.KEY_HEIGHT)
                + " pause " + (gap < 900_000 ? "out" : "in " + gap) + " refuses " + refused);
        ex.release();
    }

    interface Use {
        /** False when the object is of no use any more. */
        boolean once();
    }

    /** Releases on this thread while another one is inside the object. */
    static void releaseInUse(Use use, Runnable release) throws Exception {
        java.util.concurrent.CountDownLatch used = new java.util.concurrent.CountDownLatch(1);
        Thread t = new Thread(() -> {
            try {
                while (use.once()) used.countDown();
            } catch (IllegalStateException e) {
                // Released.
            }
            used.countDown();
        });
        t.start();
        used.await();
        Thread.sleep(20);
        release.run();
        t.join();
    }

    void releases(int video) throws Exception {
        String sound = "";
        for (int i = 0; i < 10; i++) {
            MediaPlayer p = new MediaPlayer();
            try (AssetFileDescriptor fd = getAssets().openFd("clip.mp4")) {
                p.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
            }
            p.prepare();
            releaseInUse(() -> p.getCurrentPosition() >= 0, p::release);

            MediaExtractor ex = open();
            MediaFormat f = ex.getTrackFormat(video);
            ex.release();
            MediaCodec c = MediaCodec.createDecoderByType(f.getString(MediaFormat.KEY_MIME));
            c.configure(f, null, null, 0);
            c.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            releaseInUse(() -> {
                c.dequeueOutputBuffer(info, 50_000);
                return true;
            }, c::release);

            // Silence; the write waits for room.
            android.media.AudioTrack.Builder b = new android.media.AudioTrack.Builder()
                    .setAudioFormat(new android.media.AudioFormat.Builder()
                            .setSampleRate(48000)
                            .setEncoding(android.media.AudioFormat.ENCODING_PCM_16BIT)
                            .setChannelMask(android.media.AudioFormat.CHANNEL_OUT_STEREO)
                            .build())
                    .setBufferSizeInBytes(19200);
            android.media.AudioTrack t;
            try {
                t = b.build();
            } catch (UnsupportedOperationException e) {
                // Right on a PC without an audio output; the test checks that it is one.
                sound = " without a track";
                continue;
            }
            t.play();
            byte[] silence = new byte[192000];
            releaseInUse(() -> t.write(silence, 0, silence.length) > 0, t::release);
        }
        report("releases in use ok" + sound);
    }

    void encodeSurface(boolean persistent) throws Exception {
        String tag = persistent ? "persistent surface " : "input surface ";
        MediaFormat f = encoderFormat(160);
        MediaCodec enc = MediaCodec.createEncoderByType("video/avc");
        String refused = "";
        if (!persistent) {
            enc.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
            refused = " refuses " + thrown(enc::createInputSurface);
            enc.reset();
        }
        f.setInteger(MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        enc.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        Surface s;
        if (persistent) {
            s = MediaCodec.createPersistentInputSurface();
            enc.setInputSurface(s);
        } else {
            s = enc.createInputSurface();
        }
        enc.start();
        String drawn = persistent ? drawCanvas(s) : drawGl(s, surfaceTime(0));
        enc.signalEndOfInputStream();
        MediaCodec dec = null;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        int frames = 0, back = 0, worst = 0;
        boolean ended = false, decoded = false, timesOk = true;
        long last = -1, end = SystemClock.uptimeMillis() + 20000;
        while (!decoded && SystemClock.uptimeMillis() < end) {
            int out = ended ? -1 : enc.dequeueOutputBuffer(info, TIMEOUT_US);
            if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                dec = MediaCodec.createDecoderByType("video/avc");
                dec.configure(enc.getOutputFormat(), null, null, 0);
                dec.start();
            } else if (out >= 0) {
                boolean config = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
                ended = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                if (!config) {
                    int in = dec.dequeueInputBuffer(5_000_000);
                    dec.getInputBuffer(in).put(enc.getOutputBuffer(out));
                    dec.queueInputBuffer(in, 0, info.size, info.presentationTimeUs, info.flags);
                    if (info.size > 0) {
                        timesOk &= persistent ? info.presentationTimeUs > last
                                : info.presentationTimeUs == surfaceTime(frames);
                        last = info.presentationTimeUs;
                        frames++;
                    }
                }
                enc.releaseOutputBuffer(out, false);
            }
            int shown = dec == null ? -1 : dec.dequeueOutputBuffer(info, ended ? TIMEOUT_US : 0);
            if (shown < 0) continue;
            if (info.size > 0) {
                try (Image image = dec.getOutputImage(shown)) {
                    Image.Plane[] p = image.getPlanes();
                    int y = 16 + Math.round(gray(back) * 219 / 255f);
                    worst = Math.max(worst, off(p, 40, 30, y, 128, 128));
                    worst = Math.max(worst, off(p, 120, 30, 81, 90, 240));
                    worst = Math.max(worst, off(p, 80, 90, 41, 240, 110));
                }
                back++;
            }
            dec.releaseOutputBuffer(shown, false);
            decoded = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
        }
        if (dec != null) dec.release();
        enc.stop();
        enc.release();
        s.release();
        report(tag + "drawn " + drawn + " encoded " + frames + " times " + (timesOk ? "ok" : "wrong")
                + " decoded " + back + " color error " + (worst <= 6 ? "ok" : String.valueOf(worst))
                + refused);
    }

    void player(boolean fromDataSource) throws Exception {
        String tag = fromDataSource ? "ds player" : "player";
        HandlerThread ht = new HandlerThread("player-events");
        ht.start();
        CountDownLatch prepared = new CountDownLatch(1);
        Semaphore completions = new Semaphore(0), seeks = new Semaphore(0);
        final int[] size = {-1, -1};
        final String[] error = {null};
        MediaPlayer[] holder = new MediaPlayer[1];
        byte[] bytes = fromDataSource ? clipBytes() : null;
        new Handler(ht.getLooper()).post(() -> {
            MediaPlayer p = new MediaPlayer();
            holder[0] = p;
            p.setOnPreparedListener(mp -> prepared.countDown());
            p.setOnCompletionListener(mp -> completions.release());
            p.setOnSeekCompleteListener(mp -> seeks.release());
            p.setOnVideoSizeChangedListener((mp, w, h) -> {
                size[0] = w;
                size[1] = h;
            });
            p.setOnErrorListener((mp, what, extra) -> {
                error[0] = what + "/" + extra;
                prepared.countDown();
                completions.release();
                return true;
            });
            try {
                if (fromDataSource) {
                    p.setDataSource(new BytesSource(bytes));
                } else {
                    try (AssetFileDescriptor fd = getAssets().openFd("clip.mp4")) {
                        p.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
                    }
                }
                p.prepareAsync();
            } catch (IOException e) {
                error[0] = e.toString();
                prepared.countDown();
            }
        });
        prepared.await(20, TimeUnit.SECONDS);
        MediaPlayer p = holder[0];
        if (error[0] != null) {
            report(tag + " error " + error[0]);
            p.release();
            ht.quitSafely();
            return;
        }
        report(tag + " duration " + p.getDuration() + " size " + size[0] + "x" + size[1]);
        long t0 = SystemClock.uptimeMillis();
        p.start();
        Thread.sleep(300);
        int mid = p.getCurrentPosition();
        boolean done = completions.tryAcquire(20, TimeUnit.SECONDS);
        long ms = SystemClock.uptimeMillis() - t0;
        report(tag + " " + (done && error[0] == null ? "completed" : "not completed " + error[0])
                + " after " + ms + " position at 300 ms " + mid + " end " + p.getCurrentPosition());
        if (!fromDataSource && done) {
            // seekTo after the end, then play from there: exactly (SEEK_CLOSEST),
            // and to the sync sample before (seekTo(int); the clip's only one
            // is its first frame).
            for (int mode : new int[] {MediaPlayer.SEEK_CLOSEST, MediaPlayer.SEEK_PREVIOUS_SYNC}) {
                p.seekTo(500, mode);
                boolean seeked = seeks.tryAcquire(5, TimeUnit.SECONDS);
                int at = p.getCurrentPosition();
                t0 = SystemClock.uptimeMillis();
                p.start();
                Thread.sleep(200);
                int playing = p.getCurrentPosition();
                boolean done2 = completions.tryAcquire(20, TimeUnit.SECONDS);
                report("player seek " + (mode == MediaPlayer.SEEK_CLOSEST ? "closest " : "sync ")
                        + (seeked ? "completed" : "missing") + " position " + at + " at 200 ms "
                        + playing + (done2 ? " then completed after " + (SystemClock.uptimeMillis() - t0)
                                           : " then not completed"));
            }
            // Looping: no completion while it loops.
            p.setLooping(true);
            p.start();
            boolean ended = completions.tryAcquire(2500, TimeUnit.MILLISECONDS);
            boolean playing = p.isPlaying();
            int pos = p.getCurrentPosition();
            p.setLooping(false);
            boolean done3 = completions.tryAcquire(5, TimeUnit.SECONDS);
            report("player looping " + (ended ? "completed" : "kept playing") + " playing " + playing
                    + " position " + pos + " then " + (done3 ? "completed" : "not completed"));
        }
        p.release();
        ht.quitSafely();
    }

    /** A MediaPlayer's events, in the order they come. */
    static class Events {
        final BlockingQueue<String> all = new LinkedBlockingQueue<>();

        void listen(String name, MediaPlayer p) {
            p.setOnPreparedListener(mp -> all.add(name + "prepared"));
            p.setOnCompletionListener(mp -> all.add(name + "completed"));
            p.setOnErrorListener((mp, what, extra) -> all.add(name + "error " + what + "/" + extra));
            p.setOnInfoListener((mp, what, extra) -> all.add(name + "info " + what));
        }

        /** The next event, but for the first picture's. */
        String next(int ms) throws InterruptedException {
            String e;
            do {
                e = all.poll(ms, TimeUnit.MILLISECONDS);
            } while (e != null && e.endsWith("info " + MediaPlayer.MEDIA_INFO_VIDEO_RENDERING_START));
            return e == null ? "nothing" : e;
        }
    }

    /** What the app hears of a call: an exception, or the event that follows. */
    static String heard(Events events, Runnable call) throws InterruptedException {
        try {
            call.run();
        } catch (IllegalStateException e) {
            return "thrown";
        }
        return events.next(5000);
    }

    static String heardOfAll(Events events, MediaPlayer p) throws InterruptedException {
        return heard(events, p::start) + ", " + heard(events, p::pause) + ", "
                + heard(events, p::stop) + ", " + heard(events, () -> p.seekTo(100));
    }

    /** Runs `call` on another thread: whether it ended within 5 s. */
    static boolean ends(Runnable call) throws InterruptedException {
        Thread t = new Thread(call);
        t.start();
        t.join(5000);
        return !t.isAlive();
    }

    void playerStates() throws Exception {
        byte[] clip = clipBytes();
        Events events = new Events();
        MediaPlayer p = new MediaPlayer();
        events.listen("", p);
        report("player idle: " + heardOfAll(events, p));
        // A source as slow as a far server: it answers when it is let go.
        CountDownLatch answer = new CountDownLatch(1);
        BytesSource slow = new BytesSource(clip) {
            @Override
            public int readAt(long position, byte[] buffer, int offset, int size) {
                try {
                    answer.await();
                } catch (InterruptedException e) {
                    return -1;
                }
                return super.readAt(position, buffer, offset, size);
            }
        };
        p.setDataSource(slow);
        report("player with a source: " + heardOfAll(events, p));
        p.prepareAsync();
        boolean ended = ends(() -> {
            p.isPlaying();
            p.setVolume(1f, 1f);
            p.setLooping(false);
            p.getCurrentPosition();
        });
        String start = ended ? heard(events, p::start) : "not asked";
        // Another player gives up while its source has not answered.
        MediaPlayer q = new MediaPlayer();
        events.listen("given up: ", q);
        q.setDataSource(slow);
        q.prepareAsync();
        boolean reset = ends(q::reset);
        answer.countDown();
        report("player preparing: calls " + (ended ? "end" : "wait") + ", start " + start
                + ", reset " + (reset ? "ends" : "waits") + ", then " + events.next(10000));
        // It is as new.
        q.setDataSource(new BytesSource(clip));
        q.prepare();
        report("player prepared after a reset: " + events.next(5000));
        q.release();
        p.start();
        report("player started: " + events.next(10000));
        p.release();
        report("player released: " + heardOfAll(events, p) + ", then " + events.next(200));
    }

    MediaPlayer prepared(Events events, String name) throws IOException, InterruptedException {
        MediaPlayer p = new MediaPlayer();
        events.listen(name, p);
        p.setDataSource(new BytesSource(clipBytes()));
        p.prepare();
        events.next(5000);
        return p;
    }

    void playerNext() throws Exception {
        Events events = new Events();
        MediaPlayer a = prepared(events, "a "), b = prepared(events, "b ");
        MediaPlayer idle = new MediaPlayer();
        report("next player refuses "
                + thrown(() -> {
                    a.setNextMediaPlayer(a);
                    return null;
                }) + " "
                + thrown(() -> {
                    a.setNextMediaPlayer(idle);
                    return null;
                }) + " "
                + thrown(() -> {
                    idle.setNextMediaPlayer(a);
                    return null;
                }));
        idle.release();
        // A pair that names each other, as players of endless music do.
        a.setNextMediaPlayer(b);
        b.setNextMediaPlayer(a);
        long t0 = SystemClock.uptimeMillis();
        a.start();
        String first = events.next(10000), second = events.next(10000);
        boolean playing = b.isPlaying() && !a.isPlaying();
        b.setNextMediaPlayer(null);
        String third = events.next(10000);
        long ms = SystemClock.uptimeMillis() - t0;
        report("next player: " + first + ", " + second + ", playing " + playing + ", " + third + ", "
                + events.next(1500) + " after " + ms);
        a.release();
        b.release();
    }

    byte[] clipBytes() throws IOException {
        try (InputStream in = getAssets().open("clip.mp4")) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] b = new byte[16384];
            int n;
            while ((n = in.read(b)) > 0) out.write(b, 0, n);
            return out.toByteArray();
        }
    }

    /** The clip from memory, as an app's own source. */
    static class BytesSource extends MediaDataSource {
        final byte[] data;

        BytesSource(byte[] data) {
            this.data = data;
        }

        @Override
        public int readAt(long position, byte[] buffer, int offset, int size) {
            if (position >= data.length) return -1;
            int n = (int) Math.min(size, data.length - position);
            System.arraycopy(data, (int) position, buffer, offset, n);
            return n;
        }

        @Override
        public long getSize() {
            return data.length;
        }

        @Override
        public void close() {}
    }

    /** Samples per track: {video, audio}. */
    static int[] countSamples(MediaExtractor ex) {
        int[] counts = new int[2];
        for (int i = 0; i < ex.getTrackCount(); i++) ex.selectTrack(i);
        ByteBuffer b = ByteBuffer.allocate(1 << 20);
        while (ex.getSampleTrackIndex() >= 0) {
            String mime = ex.getTrackFormat(ex.getSampleTrackIndex()).getString(MediaFormat.KEY_MIME);
            if (ex.readSampleData(b, 0) >= 0) counts[mime.startsWith("video/") ? 0 : 1]++;
            ex.advance();
        }
        return counts;
    }

    void extractorFromDataSource() throws Exception {
        MediaExtractor ds = new MediaExtractor();
        ds.setDataSource(new BytesSource(clipBytes()));
        int[] a = countSamples(ds);
        ds.release();
        MediaExtractor fd = open();
        int[] b = countSamples(fd);
        fd.release();
        report("ds extractor video " + a[0] + " audio " + a[1] + " fd video " + b[0] + " audio " + b[1]);
    }

    static int shader(int type, String src) {
        int s = GLES20.glCreateShader(type);
        GLES20.glShaderSource(s, src);
        GLES20.glCompileShader(s);
        return s;
    }

    /** Video to a SurfaceTexture's Surface, read back with OpenGL ES. */
    void surfaceDecode(int track) throws Exception {
        EGLDisplay d = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] v = new int[2];
        EGL14.eglInitialize(d, v, 0, v, 1);
        int[] attrs = {EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_ALPHA_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT, EGL14.EGL_NONE};
        EGLConfig[] cfg = new EGLConfig[1];
        int[] n = new int[1];
        if (!EGL14.eglChooseConfig(d, attrs, 0, cfg, 0, 1, n, 0) || n[0] == 0) {
            report("surface failed no EGL config");
            return;
        }
        EGLContext ctx = EGL14.eglCreateContext(d, cfg[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        EGLSurface pb = EGL14.eglCreatePbufferSurface(d, cfg[0],
                new int[] {EGL14.EGL_WIDTH, 160, EGL14.EGL_HEIGHT, 120, EGL14.EGL_NONE}, 0);
        if (!EGL14.eglMakeCurrent(d, pb, pb, ctx)) {
            report("surface failed eglMakeCurrent 0x" + Integer.toHexString(EGL14.eglGetError()));
            return;
        }
        int[] tex = new int[1];
        GLES20.glGenTextures(1, tex, 0);
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, tex[0]);
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MIN_FILTER,
                GLES20.GL_NEAREST);
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MAG_FILTER,
                GLES20.GL_NEAREST);
        int prog = GLES20.glCreateProgram();
        GLES20.glAttachShader(prog, shader(GLES20.GL_VERTEX_SHADER,
                "attribute vec2 p; varying vec2 t;"
                + " void main() { t = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }"));
        GLES20.glAttachShader(prog, shader(GLES20.GL_FRAGMENT_SHADER,
                "#extension GL_OES_EGL_image_external : require\n"
                + "precision mediump float; varying vec2 t; uniform samplerExternalOES s;"
                + " void main() { gl_FragColor = texture2D(s, t); }"));
        GLES20.glLinkProgram(prog);
        GLES20.glUseProgram(prog);
        ByteBuffer quad = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder());
        quad.asFloatBuffer().put(new float[] {-1, -1, 1, -1, -1, 1, 1, 1});
        int loc = GLES20.glGetAttribLocation(prog, "p");
        GLES20.glEnableVertexAttribArray(loc);
        GLES20.glVertexAttribPointer(loc, 2, GLES20.GL_FLOAT, false, 0, quad);

        HandlerThread ht = new HandlerThread("frames");
        ht.start();
        Semaphore available = new Semaphore(0);
        SurfaceTexture st = new SurfaceTexture(tex[0]);
        st.setDefaultBufferSize(160, 120);
        st.setOnFrameAvailableListener(t -> available.release(), new Handler(ht.getLooper()));
        Surface surface = new Surface(st);

        MediaExtractor ex = open();
        ex.selectTrack(track);
        MediaFormat format = ex.getTrackFormat(track);
        MediaCodec c = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
        c.configure(format, surface, null, 0);
        c.start();
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        boolean inputDone = false, nullBuffers = true;
        int spread = 0;
        int frames = 0, shown = 0;
        double worst = 0;
        ByteBuffer px = ByteBuffer.allocateDirect(4).order(ByteOrder.nativeOrder());
        long end = SystemClock.uptimeMillis() + 20000;
        while (SystemClock.uptimeMillis() < end) {
            if (!inputDone) {
                int in = c.dequeueInputBuffer(TIMEOUT_US);
                if (in >= 0) {
                    int k = ex.readSampleData(c.getInputBuffer(in), 0);
                    if (k < 0) {
                        c.queueInputBuffer(in, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                        inputDone = true;
                    } else {
                        c.queueInputBuffer(in, 0, k, ex.getSampleTime(), 0);
                        ex.advance();
                    }
                }
            }
            int out = c.dequeueOutputBuffer(info, TIMEOUT_US);
            if (out < 0) continue;
            if (c.getOutputBuffer(out) != null) nullBuffers = false;
            boolean render = info.size > 0;
            c.releaseOutputBuffer(out, render);
            if (render) {
                if (available.tryAcquire(2, TimeUnit.SECONDS)) {
                    st.updateTexImage();
                    GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
                    px.clear();
                    GLES20.glReadPixels(80, 60, 1, 1, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, px);
                    int r = px.get(0) & 0xff, g = px.get(1) & 0xff, b = px.get(2) & 0xff;
                    int want = 30 + (frames % 30) * 6;
                    worst = Math.max(worst, Math.max(Math.abs(r - want),
                            Math.max(Math.abs(g - want), Math.abs(b - want))));
                    spread = Math.max(spread, Math.max(r, Math.max(g, b)) - Math.min(r, Math.min(g, b)));
                    shown++;
                }
                frames++;
            }
            if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) break;
        }
        c.stop();
        c.release();
        ex.release();
        surface.release();
        st.release();
        ht.quitSafely();
        EGL14.eglMakeCurrent(d, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
        EGL14.eglDestroySurface(d, pb);
        EGL14.eglDestroyContext(d, ctx);
        report("surface frames " + frames + " shown " + shown + " color error " + Math.round(worst)
                + " channel spread " + spread + " buffers " + (nullBuffers ? "null" : "present"));
    }
}
