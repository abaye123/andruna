package org.andruna.recognizer;

import android.app.AppOpsManager;
import android.content.Intent;
import android.os.Bundle;
import android.os.Process;
import android.os.RemoteException;
import android.speech.RecognitionService;
import android.speech.SpeechRecognizer;
import android.util.Log;

import java.util.ArrayList;
import java.util.List;

/** Recognises the same text always, or does what the request says ("mode"). */
public class FixedService extends RecognitionService {
    static ArrayList<String> text(String pkg) {
        return new ArrayList<>(List.of("fixed text of " + pkg));
    }

    private void say(String s) {
        Log.w("Recognizer", "recognizer: " + s);
    }

    /** Whether it might open the microphone now: 0 is yes. */
    private int microphone() {
        return getSystemService(AppOpsManager.class).unsafeCheckOpNoThrow(
                AppOpsManager.OPSTR_RECORD_AUDIO, Process.myUid(), getPackageName());
    }

    private void give(Callback c) {
        try {
            Bundle b = new Bundle();
            b.putStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION, text(getPackageName()));
            c.results(b);
        } catch (RemoteException e) {
            say("FAILED " + e);
        }
    }

    @Override
    protected void onStartListening(Intent intent, Callback c) {
        String mode = intent.getStringExtra("mode");
        say("start " + mode + " for " + c.getCallingAttributionSource().getPackageName()
                + " microphone=" + microphone());
        try {
            c.readyForSpeech(new Bundle());
        } catch (RemoteException e) {
            say("FAILED " + e);
        }
        switch (mode) {
            case "ok":
                give(c);
                break;
            case "die":
                Process.killProcess(Process.myPid());
                break;
            default:
                // "wait": for stop or cancel.
                break;
        }
    }

    @Override
    protected void onStopListening(Callback c) {
        say("stop microphone=" + microphone());
        give(c);
    }

    @Override
    protected void onCancel(Callback c) {
        say("cancel");
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
        say("destroyed");
    }
}
