package org.andruna.capture;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTimestamp;
import android.media.MediaRecorder;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;

/**
 * Audio capture and the RECORD_AUDIO runtime permission (ADR 0134). On start
 * it reports whether it holds the permission and whether an AudioRecord, an
 * AAudio input stream and an OpenSL ES recorder open (they must not without
 * it), then asks for the permission with {@code requestPermissions}. With
 * the result it reports the permission again and, when granted, records
 * 500 ms on each of the three (the frames each delivered), then 2 s on a
 * float stereo 16 kHz AudioRecord (frames, level) and 2 s with MediaRecorder
 * into an M4A file (its size and first box). Without a microphone each
 * reports the error Android gives (ADR 0176).
 *
 * <p>Each event is logged as a warning ("capture-app: ..."), which sysd's
 * log keeps; crates/andruna-sysd/tests/audio_capture.rs answers the
 * permission dialog and reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "CaptureApp";
    static final int RATE = 48000;
    static final int REQUEST = 7;
    long mStart;

    static {
        System.loadLibrary("capturetest");
    }

    /** Opens an AAudio input stream and reads `ms` of it; a summary line. */
    static native String aaudioCapture(int ms);

    /** Records `ms` with an OpenSL ES recorder; a summary line. */
    static native String openslCapture(int ms);

    void report(String what) {
        Log.w(TAG, "capture-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    String held() {
        return checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                == PackageManager.PERMISSION_GRANTED ? "granted" : "denied";
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        report("permission " + held());
        if (held().equals("denied")) {
            // Without the permission nothing captures.
            report("record before " + audioRecord(100));
            report("aaudio before " + aaudioCapture(100));
            report("opensl before " + openslCapture(100));
        }
        requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, REQUEST);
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
            if (held().equals("granted")) {
                report("record " + audioRecord(500));
                report("aaudio " + aaudioCapture(500));
                report("opensl " + openslCapture(500));
                report("float " + floatRecord(2000));
                AudioManager am = getSystemService(AudioManager.class);
                am.setMicrophoneMute(true);
                SystemClock.sleep(200);
                report("muted " + floatRecord(1000));
                am.setMicrophoneMute(false);
                SystemClock.sleep(200);
                report("unmuted " + floatRecord(1000));
                report("recorder " + mediaRecorder(2000));
            } else {
                report("record denied " + audioRecord(100));
            }
            report("done");
            finish();
        }).start();
    }

    /** Records `ms` on an AudioRecord (16-bit mono); a summary line. */
    static String audioRecord(int ms) {
        int min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord r;
        try {
            r = new AudioRecord(MediaRecorder.AudioSource.MIC, RATE,
                    AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
                    Math.max(min, RATE / 5 * 2));
        } catch (RuntimeException e) {
            return "threw " + e;
        }
        if (r.getState() != AudioRecord.STATE_INITIALIZED) {
            r.release();
            return "uninitialized min=" + min;
        }
        short[] buf = new short[RATE / 100];
        int frames = 0;
        r.startRecording();
        int state = r.getRecordingState();
        long end = SystemClock.uptimeMillis() + ms;
        while (SystemClock.uptimeMillis() < end) {
            int n = r.read(buf, 0, buf.length);
            if (n < 0) {
                r.release();
                return "read error " + n;
            }
            frames += n;
        }
        AudioTimestamp ts = new AudioTimestamp();
        int t = r.getTimestamp(ts, AudioTimestamp.TIMEBASE_MONOTONIC);
        r.stop();
        r.release();
        return "frames=" + frames + " recording=" + (state == AudioRecord.RECORDSTATE_RECORDING)
                + " rate=" + r.getSampleRate() + " min=" + min + " timestamp=" + t + ":"
                + ts.framePosition;
    }

    /**
     * Records `ms` on a float stereo 16 kHz AudioRecord (Windows' engine
     * converts the rate and the channels); frames and the RMS level.
     */
    static String floatRecord(int ms) {
        int rate = 16000;
        int min = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_FLOAT);
        if (min <= 0) {
            return "min " + min;
        }
        AudioRecord r = new AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.MIC)
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(rate)
                        .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                        .setEncoding(AudioFormat.ENCODING_PCM_FLOAT).build())
                .setBufferSizeInBytes(Math.max(min, rate * 8 / 5))
                .build();
        if (r.getState() != AudioRecord.STATE_INITIALIZED) {
            r.release();
            return "uninitialized";
        }
        float[] buf = new float[rate / 50 * 2];
        long frames = 0;
        double sum = 0;
        r.startRecording();
        long end = SystemClock.uptimeMillis() + ms;
        while (SystemClock.uptimeMillis() < end) {
            int n = r.read(buf, 0, buf.length, AudioRecord.READ_BLOCKING);
            if (n < 0) {
                r.release();
                return "read error " + n;
            }
            for (int i = 0; i < n; i++) {
                sum += buf[i] * buf[i];
            }
            frames += n / 2;
        }
        int channels = r.getChannelCount();
        r.stop();
        r.release();
        double rms = frames > 0 ? Math.sqrt(sum / (frames * 2)) : 0;
        return "frames=" + frames + " channels=" + channels + " rms_ppm="
                + Math.round(rms * 1e6);
    }

    /** Records `ms` with MediaRecorder into an M4A file; its size and first box. */
    String mediaRecorder(int ms) {
        File f = new File(getCacheDir(), "note.m4a");
        MediaRecorder m = new MediaRecorder(this);
        try {
            m.setAudioSource(MediaRecorder.AudioSource.MIC);
            m.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
            m.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
            m.setAudioSamplingRate(44100);
            m.setAudioEncodingBitRate(128000);
            m.setOutputFile(f);
            try {
                m.prepare();
            } catch (IOException | RuntimeException e) {
                return "prepare threw " + e.getClass().getName();
            }
            m.start();
            SystemClock.sleep(ms / 2);
            int amplitude = m.getMaxAmplitude();
            SystemClock.sleep(ms - ms / 2);
            // The file grows while it is recorded (ADR 0235).
            long during = f.length();
            m.stop();
            byte[] head = new byte[8];
            try (FileInputStream in = new FileInputStream(f)) {
                if (in.read(head) != 8) {
                    return "short file bytes=" + f.length();
                }
            }
            return "bytes=" + f.length() + " box=" + new String(head, 4, 4, "US-ASCII")
                    + " during=" + during + " amplitude=" + amplitude;
        } catch (IOException | RuntimeException e) {
            return "threw " + e;
        } finally {
            m.release();
        }
    }
}
