package org.andruna.speechapp;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.os.Bundle;
import android.os.SystemClock;
import android.speech.tts.TextToSpeech;
import android.speech.tts.UtteranceProgressListener;
import android.speech.tts.Voice;
import android.util.Log;

import java.io.File;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Text to speech as apps use it (docs/decisions/0239): the engine and its
 * languages and voices, ACTION_CHECK_TTS_DATA, and when there is a voice the
 * events of utterances, queue modes, stop, silence, files, rate and pitch;
 * objects shut down before they are connected, and an engine that is an
 * Android app ({@link OwnEngine}).
 *
 * <p>The voices are the test's (crates/andruna-sysd/tests/speech_app.rs):
 * each word is 3200 frames of 16 kHz sound, "long" 160000, "fail" fails,
 * "slow" takes a second to synthesize even when it was stopped, and the
 * samples say which voice spoke and at what pitch.
 *
 * <p>Each event is logged as a warning ("speech-app: ..."), which sysd's log
 * keeps.
 */
public class MainActivity extends Activity {
    static final String TAG = "SpeechApp";
    static final int CHECK = 7;
    static final long WAIT_S = 60;

    /** The events of each utterance, and its end. */
    static final class Events extends UtteranceProgressListener {
        final Map<String, List<String>> all = new HashMap<>();
        final List<String> order = new ArrayList<>();

        synchronized void add(String id, String what) {
            all.computeIfAbsent(id, k -> new ArrayList<>()).add(what);
            notifyAll();
        }

        /** Waits until {@code id} has an event that begins with {@code what} (null: its end). */
        synchronized String until(String id, String what) {
            long end = SystemClock.uptimeMillis() + WAIT_S * 1000;
            while (SystemClock.uptimeMillis() < end) {
                List<String> l = all.getOrDefault(id, new ArrayList<>());
                for (String s : l) {
                    if (what == null ? s.startsWith("done") || s.startsWith("stop")
                            || s.startsWith("error") : s.startsWith(what)) {
                        return l.toString();
                    }
                }
                try {
                    wait(500);
                } catch (InterruptedException e) {
                    break;
                }
            }
            return "timeout " + all.get(id);
        }

        @Override
        public void onBeginSynthesis(String id, int rate, int format, int channels) {
            add(id, "begin " + rate + "/" + format + "/" + channels);
        }

        @Override
        public void onStart(String id) {
            synchronized (this) {
                order.add(id);
            }
            add(id, "start");
        }

        @Override
        public void onRangeStart(String id, int start, int end, int frame) {
            add(id, "range " + start + "-" + end + "@" + frame);
        }

        @Override
        public void onDone(String id) {
            add(id, "done");
        }

        @Override
        public void onStop(String id, boolean interrupted) {
            add(id, "stop " + interrupted);
        }

        @Override
        public void onError(String id) {
            add(id, "error");
        }

        @Override
        public void onError(String id, int code) {
            add(id, "error " + code);
        }
    }

    private long mStart;
    private final CountDownLatch mChecked = new CountDownLatch(1);
    private TextToSpeech mTts;
    private final Events mEvents = new Events();

    void report(String what) {
        Log.w(TAG, "speech-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        Intent check = new Intent(TextToSpeech.Engine.ACTION_CHECK_TTS_DATA);
        ComponentName cn = check.resolveActivity(getPackageManager());
        report("check by " + (cn == null ? null : cn.getPackageName()));
        startActivityForResult(check, CHECK);
        new Thread(this::test).start();
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        report("check " + result + " "
                + data.getStringArrayListExtra(TextToSpeech.Engine.EXTRA_AVAILABLE_VOICES)
                + " missing "
                + data.getStringArrayListExtra(TextToSpeech.Engine.EXTRA_UNAVAILABLE_VOICES)
                        .size());
        mChecked.countDown();
    }

    private TextToSpeech open(String what) throws InterruptedException {
        return open(what, null);
    }

    private TextToSpeech open(String what, String engine) throws InterruptedException {
        CountDownLatch init = new CountDownLatch(1);
        int[] status = {Integer.MIN_VALUE};
        TextToSpeech tts = new TextToSpeech(this, s -> {
            status[0] = s;
            init.countDown();
        }, engine);
        init.await(WAIT_S, TimeUnit.SECONDS);
        report(what + " " + status[0]);
        return tts;
    }

    private String voice() {
        Voice v = mTts.getVoice();
        return v == null ? null : v.getName();
    }

    /** Sets the language: the answer, and the voice when it was set; else nothing changed. */
    private String set(Locale l) {
        String before = voice();
        int r = mTts.setLanguage(l);
        String after = voice();
        return r + " " + (r < 0 && java.util.Objects.equals(before, after) ? "unchanged" : after);
    }

    private String speak(String text, String id) {
        int r = mTts.speak(text, TextToSpeech.QUEUE_ADD, null, id);
        return r == TextToSpeech.SUCCESS ? mEvents.until(id, null) : "refused " + r;
    }

    /** What a file holds: its rate, its frames, and its first sample. */
    private String file(String text, String id) throws Exception {
        File f = new File(getFilesDir(), id + ".wav");
        int r = mTts.synthesizeToFile(text, null, f, id);
        if (r != TextToSpeech.SUCCESS) {
            return "refused " + r;
        }
        String e = mEvents.until(id, null);
        ByteBuffer b = ByteBuffer.wrap(Files.readAllBytes(f.toPath()))
                .order(ByteOrder.LITTLE_ENDIAN);
        return e + " " + b.getInt(24) + " Hz " + b.getInt(40) / 2 + " frames "
                + (b.capacity() - 44) / 2 + " sample " + (b.capacity() > 46 ? b.getShort(44) : 0);
    }

    private void test() {
        try {
            mChecked.await(WAIT_S, TimeUnit.SECONDS);
            mTts = open("init");
            StringBuilder engines = new StringBuilder();
            for (TextToSpeech.EngineInfo e : mTts.getEngines()) {
                engines.append(' ').append(e.name).append('|').append(e.label);
            }
            report("engines" + engines + " default " + mTts.getDefaultEngine());
            StringBuilder s = new StringBuilder("languages");
            for (String l : new String[] {"en-US", "en-AU", "en", "he-IL", "ja-JP", "sw-KE"}) {
                s.append(' ').append(l).append('=')
                        .append(mTts.isLanguageAvailable(Locale.forLanguageTag(l)));
            }
            report(s.toString());
            List<String> voices = new ArrayList<>();
            Set<Voice> all = mTts.getVoices();
            for (Voice v : all) {
                voices.add(v.getName() + "|" + v.getLocale().toLanguageTag() + "|"
                        + v.isNetworkConnectionRequired());
            }
            Collections.sort(voices);
            report("voices " + voices);
            mTts.setOnUtteranceProgressListener(mEvents);
            if (all.isEmpty()) {
                report("set en-US " + set(Locale.US));
                report("nothing speaks " + speak("one xyzzy", "none"));
                report("silence " + silence(100, "quiet"));
            } else {
                speech();
            }
            defaultLanguage();
            early();
            ownEngine();
            mTts.shutdown();
            report("after shutdown " + mTts.speak("one", TextToSpeech.QUEUE_ADD, null, "late"));
        } catch (Exception e) {
            report("threw " + e);
            Log.w(TAG, e);
        }
        report("done");
    }

    /** The engine's default language is the system's, whatever the app made its own. */
    private void defaultLanguage() throws InterruptedException {
        Locale system = getSystemService(android.app.LocaleManager.class)
                .getSystemLocales().get(0);
        Locale app = Locale.getDefault();
        Locale.setDefault(Locale.forLanguageTag("sw-KE"));
        try {
            TextToSpeech tts = open("third init");
            Locale l = tts.getDefaultLanguage();
            report("default language " + (l.getISO3Language().equals(system.getISO3Language())
                    ? "the system's" : l + ", not " + system));
            tts.shutdown();
        } finally {
            Locale.setDefault(app);
        }
    }

    private static int threads(String name) {
        int n = 0;
        for (Thread t : Thread.getAllStackTraces().keySet()) {
            if (t.getName().equals(name)) {
                n++;
            }
        }
        return n;
    }

    /** Objects shut down before they are connected leave nothing behind. */
    private void early() {
        for (int i = 0; i < 10; i++) {
            new TextToSpeech(this, s -> { }).shutdown();
        }
        // mTts keeps the engine; the sessions of the others end meanwhile.
        SystemClock.sleep(3000);
        report("shut down early leaves " + threads("SynthThread") + " synthesis and "
                + threads("TtsEvents") + " event threads");
    }

    /** An engine that is an Android app: without a binder, then with one. */
    private void ownEngine() throws InterruptedException {
        OwnEngine.sNone = true;
        open("own engine without a binder", getPackageName()).shutdown();
        OwnEngine.sNone = false;
        TextToSpeech tts = open("own engine", getPackageName());
        Events events = new Events();
        tts.setOnUtteranceProgressListener(events);
        int r = tts.speak("one", TextToSpeech.QUEUE_ADD, null, "own");
        report("own engine speaks " + (r == TextToSpeech.SUCCESS ? events.until("own", null)
                : "refused " + r));
        tts.shutdown();
    }

    private String silence(long ms, String id) {
        int r = mTts.playSilentUtterance(ms, TextToSpeech.QUEUE_ADD, id);
        return r == TextToSpeech.SUCCESS ? mEvents.until(id, null) : "refused " + r;
    }

    private void speech() throws Exception {
        // A PC may have none, as CI's do: what is played fails, the rest works.
        boolean output = AudioTrack.getMinBufferSize(16_000, AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT) > 0;
        report("sound output " + output);
        report("set en-US " + set(Locale.US));
        report("set he-IL " + set(Locale.forLanguageTag("he-IL")));
        // Not set: the language stays.
        report("set ja-JP " + set(Locale.JAPAN));
        mTts.setAudioAttributes(new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build());
        report("speak " + speak("one two xyzzy", "a"));
        report("blank " + speak(" ", "blank"));
        report("fail " + speak("fail", "fail"));
        report("silence " + silence(100, "quiet"));
        StringBuilder tooLong = new StringBuilder();
        while (tooLong.length() <= TextToSpeech.getMaxSpeechInputLength()) {
            tooLong.append("one ");
        }
        report("too long " + speak(tooLong.toString(), "too-long"));

        // In order, with the volume and the pan of one of them.
        Bundle p = new Bundle();
        p.putFloat(TextToSpeech.Engine.KEY_PARAM_VOLUME, 0.5f);
        p.putFloat(TextToSpeech.Engine.KEY_PARAM_PAN, -1f);
        mEvents.order.clear();
        mTts.speak("one", TextToSpeech.QUEUE_ADD, p, "q1");
        // The bundle is the app's again when speak returns.
        p.clear();
        mTts.playSilentUtterance(100, TextToSpeech.QUEUE_ADD, "q2");
        mTts.speak("two", TextToSpeech.QUEUE_ADD, null, "q3");
        String end = mEvents.until("q3", null);
        report("queue " + mEvents.order + (end.endsWith("done]") ? "" : " " + end));

        if (output) {
            // Flush: what is spoken stops, what waits never starts.
            mTts.speak("long", TextToSpeech.QUEUE_ADD, null, "f1");
            mTts.speak("one", TextToSpeech.QUEUE_ADD, null, "f2");
            mEvents.until("f1", "start");
            mTts.speak("one", TextToSpeech.QUEUE_FLUSH, null, "f3");
            report("flushed " + last("f1") + ", " + last("f2") + ", " + last("f3"));
        }

        // A stopped utterance that is still synthesized keeps a place for a
        // while; the last one waits for it and is heard.
        for (int i = 0; i < 8; i++) {
            mTts.speak("slow", TextToSpeech.QUEUE_FLUSH, null, "k" + i);
            SystemClock.sleep(60);
        }
        mTts.speak("one", TextToSpeech.QUEUE_FLUSH, null, "typed");
        report("typed " + last("k0").split(" ")[0] + ", " + last("k7").split(" ")[0] + ", "
                + mEvents.until("typed", null));

        // A second object of the app has the same engine and its own queue.
        TextToSpeech other = open("second init");
        if (output) {
            mTts.speak("long", TextToSpeech.QUEUE_ADD, null, "s1");
            mEvents.until("s1", "start");
            other.stop();
            SystemClock.sleep(300);
            report("other speaking=" + other.isSpeaking());
        }
        other.shutdown();
        if (output) {
            long t = SystemClock.uptimeMillis();
            report("stop " + mTts.stop() + " " + last("s1") + " soon="
                    + (SystemClock.uptimeMillis() - t < 2000));
        }

        report("file " + file("one two", "file"));
        mTts.setSpeechRate(2f);
        mTts.setPitch(0.5f);
        report("fast file " + file("one two", "fast"));
        mTts.setSpeechRate(1f);
        mTts.setPitch(1f);
        for (Voice v : new java.util.TreeSet<>(names().keySet()).stream().map(names()::get)
                .toArray(Voice[]::new)) {
            report("voice " + v.getName() + " " + mTts.setVoice(v) + " " + file("one", "v"
                    + v.getName().replace(' ', '-')));
        }
        report("no voice " + mTts.setVoice(new Voice("Nobody", Locale.US, Voice.QUALITY_NORMAL,
                Voice.LATENCY_NORMAL, false, Collections.emptySet())));
    }

    private Map<String, Voice> names() {
        Map<String, Voice> m = new HashMap<>();
        for (Voice v : mTts.getVoices()) {
            m.put(v.getName(), v);
        }
        return m;
    }

    /** How the utterance ended. */
    private String last(String id) {
        String l = mEvents.until(id, null);
        return l.substring(Math.max(l.lastIndexOf(','), l.lastIndexOf('[')) + 1).trim()
                .replace("]", "");
    }
}
