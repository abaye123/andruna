package org.andruna.mute;

import android.app.Activity;
import android.media.AudioManager;
import android.os.Bundle;
import android.util.Log;

/** Mutes the microphone and never turns it on again (ADR 0273). */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        AudioManager am = getSystemService(AudioManager.class);
        boolean before = am.isMicrophoneMute();
        am.setMicrophoneMute(true);
        Log.w("Mute", "mute-app: muted " + before + " then " + am.isMicrophoneMute());
    }
}
