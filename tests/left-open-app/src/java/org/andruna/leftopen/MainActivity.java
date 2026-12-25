package org.andruna.leftopen;

import android.app.Activity;
import android.content.Intent;
import android.media.MediaCodec;
import android.media.MediaDataSource;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaMuxer;
import android.media.MediaPlayer;
import android.os.Bundle;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;

import java.io.File;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;

/**
 * What an app leaves open when its process ends, and a player that is let
 * go inside its own source (crates/andruna-sysd/tests/left_open_app.rs).
 * Lines start with "left: "; the process stays until the test ends it.
 */
public class MainActivity extends Activity {
    /** As many operations as sysd keeps for one app. */
    private static final int OPERATIONS = 32;

    /** Kept, so that nothing is collected while the process runs. */
    private static final List<Cipher> sCiphers = new ArrayList<>();

    private static void say(String s) {
        Log.w("test", "left: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                operations();
                byte[] clip = pictures();
                for (int i = 0; i < 3; i++) {
                    say("released inside: " + inside(clip, true));
                    say("reset inside: " + inside(clip, false));
                }
                startActivity(new Intent(this, FormActivity.class));
                say("form gone: " + FormActivity.sGone.await(30, TimeUnit.SECONDS));
                say("ready");
            } catch (Throwable t) {
                say("failed " + Log.getStackTraceString(t).replace('\n', '|'));
            }
        }, "left-open").start();
    }

    /** Starts operations of the keystore and finishes none. */
    private static void operations() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        if (!ks.containsAlias("key")) {
            KeyGenerator g = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            g.init(new KeyGenParameterSpec.Builder("key", KeyProperties.PURPOSE_ENCRYPT)
                    .setBlockModes("GCM").setEncryptionPaddings("NoPadding").build());
            g.generateKey();
        }
        SecretKey key = (SecretKey) ks.getKey("key", null);
        String stopped = "";
        for (int i = 0; i < OPERATIONS; i++) {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            try {
                c.init(Cipher.ENCRYPT_MODE, key);
            } catch (Exception e) {
                stopped = " then " + e.getClass().getSimpleName();
                break;
            }
            sCiphers.add(c);
        }
        say("operations " + sCiphers.size() + stopped);
    }

    /**
     * The clip without its sound. Each picture gets a filler unit of H.264,
     * so that the file is read while it plays, not all of it before.
     */
    private byte[] pictures() throws Exception {
        File all = new File(getCacheDir(), "all.mp4"), out = new File(getCacheDir(), "out.mp4");
        try (InputStream in = getAssets().open("clip.mp4");
                OutputStream o = Files.newOutputStream(all.toPath())) {
            in.transferTo(o);
        }
        MediaExtractor ex = new MediaExtractor();
        ex.setDataSource(all.getPath());
        MediaMuxer mux = new MediaMuxer(out.getPath(),
                MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4);
        for (int i = 0; i < ex.getTrackCount(); i++) {
            MediaFormat f = ex.getTrackFormat(i);
            if (f.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                ex.selectTrack(i);
                mux.addTrack(f);
            }
        }
        mux.start();
        ByteBuffer b = ByteBuffer.allocate(1 << 20);
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        for (int n; (n = ex.readSampleData(b, 0)) >= 0; ex.advance()) {
            b.clear();
            boolean key = (ex.getSampleFlags() & MediaExtractor.SAMPLE_FLAG_SYNC) != 0;
            b.position(n);
            b.putInt(1).put((byte) 0x0C);
            for (int i = 0; i < 300_000; i++) {
                b.put((byte) 0xFF);
            }
            b.put((byte) 0x80);
            info.set(0, b.position(), ex.getSampleTime(), key ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
            mux.writeSampleData(0, b, info);
        }
        mux.stop();
        mux.release();
        ex.release();
        return Files.readAllBytes(out.toPath());
    }

    /**
     * Plays {@code clip}; while the player's own thread reads from it, the
     * player is released or reset there. What followed.
     */
    private static String inside(byte[] clip, boolean release) throws Exception {
        MediaPlayer p = new MediaPlayer();
        CountDownLatch done = new CountDownLatch(1);
        AtomicInteger after = new AtomicInteger();
        String[] thrown = {""};
        boolean[] playing = {false};
        p.setDataSource(new MediaDataSource() {
            @Override
            public int readAt(long position, byte[] buffer, int offset, int size) {
                if (done.getCount() == 0) {
                    after.incrementAndGet();
                } else if (playing[0]) {
                    try {
                        if (release) {
                            p.release();
                        } else {
                            p.reset();
                        }
                    } catch (Throwable t) {
                        thrown[0] = " " + t;
                    }
                    // What the player had is not to be used any more.
                    byte[][] over = new byte[64][];
                    for (int i = 0; i < over.length; i++) {
                        over[i] = new byte[4096];
                    }
                    done.countDown();
                }
                if (position >= clip.length) {
                    return -1;
                }
                int n = (int) Math.min(size, clip.length - position);
                System.arraycopy(clip, (int) position, buffer, offset, n);
                return n;
            }

            @Override
            public long getSize() {
                return clip.length;
            }

            @Override
            public void close() {}
        });
        p.prepare();
        p.setLooping(true);
        playing[0] = true;
        p.start();
        boolean ended = done.await(20, TimeUnit.SECONDS);
        Thread.sleep(300);
        String s = (ended ? "back" : "never") + thrown[0] + " reads after " + after.get();
        if (!release) {
            // It is as new.
            File f = File.createTempFile("again", ".mp4");
            Files.write(f.toPath(), clip);
            p.setDataSource(f.getPath());
            p.prepare();
            p.start();
            Thread.sleep(200);
            s += " again " + p.isPlaying();
            p.release();
            f.delete();
        }
        return s;
    }
}
