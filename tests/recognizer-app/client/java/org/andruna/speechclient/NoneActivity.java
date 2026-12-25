package org.andruna.speechclient;

import android.content.ComponentName;
import android.content.Intent;
import android.speech.SpeechRecognizer;

/** There is no recogniser. */
public final class NoneActivity extends Steps {
    @Override
    void run() throws Exception {
        look();
        speak(null);
        say("listener: " + new Ear().create(null, true).start("ok").next(3));
        Ear late = new Ear().create(null, false).start("ok");
        main(() -> {
            late.recognizer.setRecognitionListener(late);
            return null;
        });
        say("listener set later: " + late.next(3));
        say("started again: " + late.start("ok").next(3));
        say("a named one: " + new Ear().create(
                new ComponentName("org.andruna.none", "org.andruna.none.Service"), true)
                .start("ok").next(3));
        try {
            main(() -> SpeechRecognizer.createOnDeviceSpeechRecognizer(this));
            say("on the device: created");
        } catch (Exception e) {
            say("on the device: " + e.getCause().getClass().getSimpleName());
        }
        startActivity(new Intent(this, ListenActivity.class));
    }
}
