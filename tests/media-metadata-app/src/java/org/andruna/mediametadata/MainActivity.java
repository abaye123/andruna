package org.andruna.mediametadata;

import android.app.Activity;
import android.content.res.AssetFileDescriptor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.media.MediaCodec;
import android.media.MediaDataSource;
import android.media.MediaExtractor;
import android.media.MediaMetadataRetriever;
import android.media.MediaMuxer;
import android.media.ThumbnailUtils;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.util.Size;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;

/**
 * MediaMetadataRetriever (ADR 0269) on the assets build.py makes: clip.mp4,
 * 30 H.264 pictures at 30 fps, 160x120, picture i a flat gray of 30 + 6 i,
 * and a tone, with texts and a cover; and song.mp3. On start it reports what
 * the files say of themselves, their covers, pictures by time and by index,
 * the same from every kind of data source, a copy of the clip with a
 * rotation and a place (MediaMuxer), ThumbnailUtils, and what is refused.
 *
 * Each report is logged at warning level (which sysd keeps), prefixed
 * "mr: "; crates/andruna-sysd/tests/media_metadata_app.rs reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "MediaMetadataApp";
    static final String[] NAMES = {
            "track", "album", "artist", "author", "composer", "date", "genre", "title", "year",
            "duration", "tracks", "writer", "mime", "albumartist", "disc", "compilation",
            "has-audio", "has-video", "width", "height", "bitrate"};

    static void report(String s) {
        Log.w(TAG, "mr: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                run();
                report("ready");
            } catch (Throwable e) {
                Log.w(TAG, "mr: failed " + e, e);
            }
            finish();
        }, "metadata-test").start();
    }

    void run() throws Exception {
        try (MediaMetadataRetriever r = asset("clip.mp4")) {
            report("clip" + texts(r));
            report("clip more rotation " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)
                    + " pictures " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_VIDEO_FRAME_COUNT)
                    + " rate " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_SAMPLERATE)
                    + " place " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_LOCATION)
                    + " image " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_HAS_IMAGE));
            report("clip cover " + cover(r));
            pictures(r);
        }
        try (MediaMetadataRetriever r = asset("song.mp3")) {
            report("song" + texts(r));
            report("song cover " + cover(r) + " picture " + r.getFrameAtTime());
        }
        sources();
        File turned = turned();
        try (MediaMetadataRetriever r = new MediaMetadataRetriever()) {
            r.setDataSource(turned.getPath());
            report("turned rotation " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)
                    + " size " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)
                    + "x" + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)
                    + " place " + r.extractMetadata(
                    MediaMetadataRetriever.METADATA_KEY_LOCATION)
                    + " cover " + cover(r)
                    + " picture " + gray(r.getFrameAtTime(), 0));
        }
        report("thumbnails"
                + " " + gray(ThumbnailUtils.createVideoThumbnail(turned, new Size(96, 96), null), 0)
                + " " + blue(ThumbnailUtils.createAudioThumbnail(
                        copy("song.mp3"), new Size(96, 96), null)));
        refused();
    }

    MediaMetadataRetriever asset(String name) throws IOException {
        MediaMetadataRetriever r = new MediaMetadataRetriever();
        try (AssetFileDescriptor fd = getAssets().openFd(name)) {
            r.setDataSource(fd.getFileDescriptor(), fd.getStartOffset(), fd.getLength());
        }
        return r;
    }

    byte[] bytes(String name) throws IOException {
        try (InputStream in = getAssets().open(name)) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] b = new byte[8192];
            for (int n; (n = in.read(b)) > 0; ) out.write(b, 0, n);
            return out.toByteArray();
        }
    }

    File copy(String name) throws IOException {
        File f = new File(getCacheDir(), name);
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(bytes(name));
        }
        return f;
    }

    /** Every text there is, with characters outside of ASCII as numbers. */
    static String texts(MediaMetadataRetriever r) {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < NAMES.length; i++) {
            String v = r.extractMetadata(i);
            if (v == null) continue;
            s.append("; ").append(NAMES[i]).append(' ');
            for (char c : v.toCharArray()) {
                if (c < 127) s.append(c); else s.append('<').append((int) c).append('>');
            }
        }
        return s.toString();
    }

    String cover(MediaMetadataRetriever r) throws IOException {
        byte[] p = r.getEmbeddedPicture();
        if (p == null) return "none";
        return (Arrays.equals(p, bytes("cover.png")) ? "same " : "other ")
                + blue(BitmapFactory.decodeByteArray(p, 0, p.length));
    }

    static String size(Bitmap b) {
        return b.getWidth() + "x" + b.getHeight();
    }

    /** The size, and whether the picture is that of the cover. */
    static String blue(Bitmap b) {
        if (b == null) return "null";
        int c = b.copy(Bitmap.Config.ARGB_8888, false).getPixel(b.getWidth() / 2, 1);
        return size(b) + (c == Color.BLUE ? " blue" : " " + Integer.toHexString(c));
    }

    /** The size, and whether the picture is the clip's nth, everywhere. */
    static String gray(Bitmap b, int n) {
        if (b == null) return "null";
        String s = size(b) + " ";
        int want = 30 + 6 * n;
        int w = b.getWidth() - 1, h = b.getHeight() - 1;
        int[][] at = {{0, 0}, {w, 0}, {0, h}, {w, h}, {w / 2, h / 2}};
        for (int[] p : at) {
            int c = b.getPixel(p[0], p[1]);
            // Windows' encoder is up to 3 off; RGB_565 has steps of 8.
            int off = b.getConfig() == Bitmap.Config.RGB_565 ? 9 : 4;
            if (Color.alpha(c) != 255 || Math.abs(Color.red(c) - want) > off
                    || Math.abs(Color.green(c) - want) > off
                    || Math.abs(Color.blue(c) - want) > off) {
                return s + Integer.toHexString(c) + " at " + p[0] + "," + p[1] + " not " + want;
            }
        }
        return s + "ok";
    }

    /** The size, and which one of all pictures it is, to the last bit. */
    static String nth(Bitmap b, List<Bitmap> all) {
        if (b == null) return "null";
        for (int i = 0; i < all.size(); i++) {
            if (b.sameAs(all.get(i))) return size(b) + " #" + i;
        }
        return size(b) + " none of them";
    }

    static void pictures(MediaMetadataRetriever r) {
        List<Bitmap> all = r.getFramesAtIndex(0, 30);
        StringBuilder s = new StringBuilder("all " + all.size());
        for (int i = 0; i < all.size(); i++) {
            String g = gray(all.get(i), i);
            if (!g.equals("160x120 ok")) s.append(" #").append(i).append(' ').append(g);
        }
        report(s.toString());
        // The clip's first picture is its only sync sample.
        report("at any time " + nth(r.getFrameAtTime(), all));
        report("at 0.5 s sync " + nth(r.getFrameAtTime(500000), all)
                + " closest " + nth(r.getFrameAtTime(
                        500000, MediaMetadataRetriever.OPTION_CLOSEST), all)
                + " next " + nth(r.getFrameAtTime(
                        500000, MediaMetadataRetriever.OPTION_NEXT_SYNC), all));
        report("after the end " + nth(r.getFrameAtTime(
                60000000, MediaMetadataRetriever.OPTION_CLOSEST), all));
        report("scaled " + gray(r.getScaledFrameAtTime(
                0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC, 80, 80), 0));
        report("by index " + nth(r.getFrameAtIndex(7), all) + " last "
                + nth(r.getFrameAtIndex(29), all));
        s = new StringBuilder("four of them");
        for (Bitmap b : r.getFramesAtIndex(3, 4)) s.append(' ').append(nth(b, all));
        report(s.toString());
        MediaMetadataRetriever.BitmapParams p = new MediaMetadataRetriever.BitmapParams();
        p.setPreferredConfig(Bitmap.Config.RGB_565);
        Bitmap b = r.getFrameAtIndex(4, p);
        report("configuration " + b.getConfig() + " " + p.getActualConfig() + " " + gray(b, 4));
    }

    static class Memory extends MediaDataSource {
        final byte[] data;

        Memory(byte[] data) {
            this.data = data;
        }

        @Override
        public int readAt(long at, byte[] b, int off, int size) {
            if (at >= data.length) return -1;
            int n = (int) Math.min(size, data.length - at);
            System.arraycopy(data, (int) at, b, off, n);
            return n;
        }

        @Override
        public long getSize() {
            return data.length;
        }

        @Override
        public void close() {}
    }

    /** One retriever on every kind of source, one after the other. */
    void sources() throws Exception {
        File f = copy("clip.mp4");
        try (MediaMetadataRetriever r = new MediaMetadataRetriever();
                MediaMetadataRetriever asset = asset("clip.mp4")) {
            String want = texts(asset);
            StringBuilder s = new StringBuilder("sources");
            for (int i = 0; i < 5; i++) {
                switch (i) {
                    case 0: r.setDataSource(f.getPath()); break;
                    case 1: r.setDataSource(this, Uri.fromFile(f)); break;
                    case 2: r.setDataSource(new Memory(bytes("clip.mp4"))); break;
                    case 3:
                        try (FileInputStream in = new FileInputStream(f)) {
                            r.setDataSource(in.getFD());
                        }
                        break;
                    default: r.setDataSource("file://" + f.getPath(), new HashMap<>());
                }
                s.append(texts(r).equals(want) ? " same " : texts(r))
                        .append(gray(r.getFrameAtIndex(2 * i), 2 * i));
            }
            report(s.toString());
        }
    }

    /** The clip again, with a rotation and a place, without texts. */
    File turned() throws Exception {
        File f = new File(getCacheDir(), "turned.mp4");
        MediaExtractor ex = new MediaExtractor();
        ex.setDataSource(copy("clip.mp4").getPath());
        MediaMuxer m = new MediaMuxer(f.getPath(), MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4);
        m.setOrientationHint(90);
        m.setLocation(48.8584f, -2.2945f);
        for (int t = 0; t < ex.getTrackCount(); t++) {
            m.addTrack(ex.getTrackFormat(t));
            ex.selectTrack(t);
        }
        m.start();
        ByteBuffer b = ByteBuffer.allocate(1 << 20);
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        for (int n; (n = ex.readSampleData(b, 0)) >= 0; ex.advance()) {
            info.set(0, n, ex.getSampleTime(), ex.getSampleFlags());
            m.writeSampleData(ex.getSampleTrackIndex(), b, info);
        }
        m.stop();
        m.release();
        ex.release();
        return f;
    }

    interface Call {
        Object run() throws Exception;
    }

    static String answer(Call c) {
        try {
            return " " + c.run();
        } catch (Exception e) {
            return " " + e.getClass().getSimpleName();
        }
    }

    void refused() throws Exception {
        MediaMetadataRetriever r = new MediaMetadataRetriever();
        String s = "without a source" + answer(() -> r.extractMetadata(9))
                + answer(r::getFrameAtTime) + answer(r::getEmbeddedPicture)
                + answer(() -> r.getFrameAtIndex(0));
        report(s);
        s = "not media" + answer(() -> {
            r.setDataSource(new Memory(new byte[5000]));
            return "accepted";
        }) + answer(() -> {
            r.setDataSource(new File(getCacheDir(), "none.mp4").getPath());
            return "accepted";
        }) + answer(() -> {
            r.setDataSource((String) null);
            return "accepted";
        });
        report(s);
        r.setDataSource(copy("clip.mp4").getPath());
        s = "not there" + answer(() -> r.getFrameAtIndex(30)) + answer(() -> r.getFramesAtIndex(28, 3))
                + answer(r::getPrimaryImage) + answer(() -> r.getFrameAtTime(0, 9));
        report(s);
        r.release();
        s = "released" + answer(() -> r.extractMetadata(9)) + answer(r::getFrameAtTime);
        r.release();
        report(s);
    }
}
