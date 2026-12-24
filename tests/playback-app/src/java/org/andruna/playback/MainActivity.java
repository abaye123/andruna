package org.andruna.playback;

import android.app.Activity;
import android.content.Context;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.media.MediaPlayer;
import android.media.PlaybackParams;
import android.media.SoundPool;
import android.media.ToneGenerator;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * How long what an app plays takes, on an AudioTrack, a MediaPlayer, a
 * SoundPool and a ToneGenerator: all of it silence, so the PC that runs the
 * test may have an output, and none at all, as CI's do. Each step is one
 * line of the log; crates/andruna-sysd/tests/playback.rs reads them.
 */
public class MainActivity extends Activity {
    static final int RATE = 22050;

    static void report(String s) {
        Log.w("Playback", "playback: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                output();
                streaming();
                fixed();
                faster();
                otherRate();
                player();
                fasterPlayer();
                pool();
                tone();
            } catch (Throwable e) {
                Log.w("Playback", "playback: failed " + e, e);
            }
            report("ready");
        }, "playback").start();
    }

    void output() {
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        // Apps take these for numbers.
        int rate = Integer.parseInt(am.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE));
        int frames =
                Integer.parseInt(am.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER));
        report("output rate " + (rate >= 8000 && rate <= 192000) + " frames "
                + (frames > 0 && frames <= rate / 10) + " native "
                + (AudioTrack.getNativeOutputSampleRate(AudioManager.STREAM_MUSIC) == rate));
    }

    static AudioTrack track(int mode, int bytes) {
        return new AudioTrack.Builder()
                .setAudioFormat(new AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build())
                .setBufferSizeInBytes(bytes)
                .setTransferMode(mode)
                .build();
    }

    /** Waits until `frames` were played; the time since `from`. */
    static long played(AudioTrack t, int frames, long from) {
        while (t.getPlaybackHeadPosition() < frames && SystemClock.uptimeMillis() - from < 10000) {
            SystemClock.sleep(5);
        }
        return SystemClock.uptimeMillis() - from;
    }

    void streaming() {
        int min = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack t = track(AudioTrack.MODE_STREAM, 2 * min);
        byte[] second = new byte[2 * RATE];
        long from = SystemClock.uptimeMillis();
        t.play();
        int wrote = t.write(second, 0, second.length);
        long ms = played(t, RATE, from);
        report("streaming state " + t.getState() + " wrote " + wrote + " played "
                + t.getPlaybackHeadPosition() + " after " + ms);
        t.release();
    }

    void fixed() {
        AudioTrack t = track(AudioTrack.MODE_STATIC, RATE);
        t.write(new byte[RATE], 0, RATE);
        long from = SystemClock.uptimeMillis();
        t.play();
        long ms = played(t, RATE / 2, from);
        report("static played " + t.getPlaybackHeadPosition() + " after " + ms);
        t.release();
    }

    /** Four seconds at four times the speed. */
    void faster() {
        AudioTrack t = track(AudioTrack.MODE_STATIC, 8 * RATE);
        t.write(new byte[8 * RATE], 0, 8 * RATE);
        t.setPlaybackParams(new PlaybackParams().setSpeed(4f));
        String refused = "no";
        try {
            t.setPlaybackParams(new PlaybackParams().setSpeed(0f));
        } catch (IllegalArgumentException e) {
            refused = "yes";
        }
        PlaybackParams now = t.getPlaybackParams();
        long from = SystemClock.uptimeMillis();
        t.play();
        long ms = played(t, 4 * RATE, from);
        report("speed " + now.getSpeed() + " pitch " + now.getPitch() + " refused " + refused
                + " played " + t.getPlaybackHeadPosition() + " after " + ms);
        t.release();
    }

    /** Four seconds as if they were of four times the rate. */
    void otherRate() {
        AudioTrack t = track(AudioTrack.MODE_STATIC, 8 * RATE);
        t.write(new byte[8 * RATE], 0, 8 * RATE);
        int before = t.getPlaybackRate();
        int set = t.setPlaybackRate(4 * RATE);
        long from = SystemClock.uptimeMillis();
        t.play();
        long ms = played(t, 4 * RATE, from);
        report("rate " + before + " set " + set + " now " + t.getPlaybackRate() + " of "
                + t.getSampleRate() + " played " + t.getPlaybackHeadPosition() + " after " + ms);
        t.release();
    }

    /** A silent WAV file. */
    File wav(int ms) throws IOException {
        int bytes = 2 * (RATE * ms / 1000);
        ByteBuffer b = ByteBuffer.allocate(44 + bytes).order(ByteOrder.LITTLE_ENDIAN);
        b.put("RIFF".getBytes()).putInt(36 + bytes).put("WAVEfmt ".getBytes()).putInt(16)
                .putShort((short) 1).putShort((short) 1).putInt(RATE).putInt(2 * RATE)
                .putShort((short) 2).putShort((short) 16).put("data".getBytes()).putInt(bytes);
        File f = new File(getCacheDir(), ms + ".wav");
        try (FileOutputStream out = new FileOutputStream(f)) {
            out.write(b.array());
        }
        return f;
    }

    void player() throws Exception {
        MediaPlayer p = new MediaPlayer();
        p.setDataSource(wav(1000).getPath());
        p.prepare();
        CountDownLatch completed = new CountDownLatch(1);
        p.setOnCompletionListener(mp -> completed.countDown());
        long from = SystemClock.uptimeMillis();
        p.start();
        boolean done = completed.await(10, TimeUnit.SECONDS);
        report("player duration " + p.getDuration() + " completed " + done + " after "
                + (SystemClock.uptimeMillis() - from));
        p.release();
    }

    static String state(MediaPlayer p) {
        return (p.isPlaying() ? "plays" : "waits") + " at " + p.getPlaybackParams().getSpeed();
    }

    /** Four seconds at four times the speed, which starts and pauses too. */
    void fasterPlayer() throws Exception {
        MediaPlayer p = new MediaPlayer();
        String early = "no";
        try {
            p.setPlaybackParams(new PlaybackParams().setSpeed(4f));
        } catch (IllegalStateException e) {
            early = "yes";
        }
        p.setDataSource(wav(4000).getPath());
        p.prepare();
        CountDownLatch completed = new CountDownLatch(1);
        p.setOnCompletionListener(mp -> completed.countDown());
        // Another value than the speed does not start it.
        p.setPlaybackParams(new PlaybackParams().setPitch(1.5f));
        String states = state(p);
        long from = SystemClock.uptimeMillis();
        p.setPlaybackParams(new PlaybackParams().setSpeed(4f));
        states += ", " + state(p);
        p.setPlaybackParams(new PlaybackParams().setSpeed(0f));
        states += ", " + state(p);
        p.start();
        states += ", " + state(p) + " pitch " + p.getPlaybackParams().getPitch();
        report("params refused early " + early + ": " + states);
        boolean done = completed.await(10, TimeUnit.SECONDS);
        report("faster player duration " + p.getDuration() + " completed " + done + " after "
                + (SystemClock.uptimeMillis() - from));
        p.release();
    }

    void pool() throws Exception {
        SoundPool pool = new SoundPool.Builder().setMaxStreams(1).build();
        CountDownLatch loaded = new CountDownLatch(1);
        pool.setOnLoadCompleteListener((s, id, status) -> loaded.countDown());
        int sound = pool.load(wav(200).getPath(), 1);
        loaded.await(10, TimeUnit.SECONDS);
        report("pool plays " + (pool.play(sound, 1f, 1f, 1, 0, 1f) != 0));
        pool.release();
    }

    void tone() {
        ToneGenerator g = new ToneGenerator(AudioManager.STREAM_MUSIC, ToneGenerator.MIN_VOLUME);
        report("tone starts " + g.startTone(ToneGenerator.TONE_DTMF_5, 100));
        g.release();
    }
}
