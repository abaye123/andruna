package org.andruna.speechclient;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Intent;
import android.os.Bundle;
import android.provider.Settings;
import android.speech.RecognitionListener;
import android.speech.RecognitionSupport;
import android.speech.RecognitionSupportCallback;
import android.speech.RecognizerIntent;
import android.speech.SpeechRecognizer;
import android.util.Log;

import java.util.ArrayList;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/** Runs steps on a thread; SpeechRecognizer wants the main one. */
abstract class Steps extends Activity {
    private CompletableFuture<String> mResult;

    abstract void run() throws Exception;

    void say(String s) {
        Log.w("SpeechClient", "speech: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(new android.view.View(this));
        new Thread(() -> {
            try {
                Thread.sleep(1_000);
                run();
                say("ready");
            } catch (Throwable t) {
                say("failed " + t);
            }
        }).start();
    }

    @Override
    public void onBackPressed() {
        say("back");
        super.onBackPressed();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        say("closed");
    }

    <T> T main(Callable<T> c) throws Exception {
        CompletableFuture<T> f = new CompletableFuture<>();
        runOnUiThread(() -> {
            try {
                f.complete(c.call());
            } catch (Throwable t) {
                f.completeExceptionally(t);
            }
        });
        return f.get(30, TimeUnit.SECONDS);
    }

    /** Names of the setting and what is there. */
    void look() {
        say("available " + SpeechRecognizer.isRecognitionAvailable(this) + ", on the device "
                + SpeechRecognizer.isOnDeviceRecognitionAvailable(this));
        say("default " + Settings.Secure.getString(getContentResolver(),
                "voice_recognition_service"));
    }

    /** ACTION_RECOGNIZE_SPEECH, to {@code app} or whatever takes it. */
    void speak(String app) throws Exception {
        mResult = new CompletableFuture<>();
        try {
            startActivityForResult(new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                    .setPackage(app), 1);
        } catch (ActivityNotFoundException e) {
            say("no speech activity");
            return;
        }
        say("speech activity: " + mResult.get(60, TimeUnit.SECONDS));
    }

    @Override
    protected void onActivityResult(int request, int code, Intent data) {
        super.onActivityResult(request, code, data);
        ArrayList<String> l = data != null
                ? data.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS) : null;
        mResult.complete(code + " " + l);
    }

    /** One recogniser and what it said. */
    final class Ear implements RecognitionListener {
        private final LinkedBlockingQueue<String> mSaid = new LinkedBlockingQueue<>();
        SpeechRecognizer recognizer;

        Ear create(ComponentName service, boolean listen) throws Exception {
            recognizer = main(() -> {
                SpeechRecognizer r = service != null
                        ? SpeechRecognizer.createSpeechRecognizer(Steps.this, service)
                        : SpeechRecognizer.createSpeechRecognizer(Steps.this);
                if (listen) {
                    r.setRecognitionListener(this);
                }
                return r;
            });
            return this;
        }

        Ear start(String mode) throws Exception {
            return main(() -> {
                recognizer.startListening(new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                        .putExtra("mode", mode));
                return this;
            });
        }

        /** Asks what it supports, and starts it ("wait") at once; what it supports. */
        String support() throws Exception {
            CompletableFuture<String> f = new CompletableFuture<>();
            main(() -> {
                recognizer.checkRecognitionSupport(
                        new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH), Runnable::run,
                        new RecognitionSupportCallback() {
                            @Override
                            public void onSupportResult(RecognitionSupport s) {
                                f.complete("support");
                            }

                            @Override
                            public void onError(int error) {
                                f.complete("support " + error);
                            }
                        });
                // At once, as before the service is there.
                recognizer.startListening(new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                        .putExtra("mode", "wait"));
                return null;
            });
            return f.get(60, TimeUnit.SECONDS);
        }

        void destroy() throws Exception {
            main(() -> {
                recognizer.destroy();
                return null;
            });
        }

        /** The next thing said, or "nothing" after {@code seconds}. */
        String next(int seconds) throws Exception {
            String s = mSaid.poll(seconds, TimeUnit.SECONDS);
            return s != null ? s : "nothing";
        }

        @Override
        public void onReadyForSpeech(Bundle params) {
            mSaid.add("listens");
        }

        @Override
        public void onError(int error) {
            mSaid.add("error " + error);
        }

        @Override
        public void onResults(Bundle b) {
            mSaid.add("" + b.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION));
        }

        @Override
        public void onBeginningOfSpeech() {}

        @Override
        public void onRmsChanged(float rmsdB) {}

        @Override
        public void onBufferReceived(byte[] buffer) {}

        @Override
        public void onEndOfSpeech() {}

        @Override
        public void onPartialResults(Bundle partialResults) {}

        @Override
        public void onEvent(int eventType, Bundle params) {}
    }
}
