package org.andruna.recognizer;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.speech.RecognizerIntent;

/** Answers ACTION_RECOGNIZE_SPEECH. */
public final class SpeakActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setResult(RESULT_OK, new Intent().putStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS,
                FixedService.text(getPackageName())));
        finish();
    }
}
