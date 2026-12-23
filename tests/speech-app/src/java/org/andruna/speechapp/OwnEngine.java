package org.andruna.speechapp;

import android.content.Intent;
import android.media.AudioFormat;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.speech.tts.SynthesisCallback;
import android.speech.tts.SynthesisRequest;
import android.speech.tts.TextToSpeech;
import android.speech.tts.TextToSpeechService;

/**
 * A text to speech engine as an Android app has one. Its binder says it is
 * the system's binder for Windows' voices, which must not matter: it is asked
 * nothing but what engines are asked.
 */
public class OwnEngine extends TextToSpeechService {
    /** Whether the next binding gets no binder. */
    static volatile boolean sNone;

    @Override
    public IBinder onBind(Intent intent) {
        if (sNone) {
            return null;
        }
        IBinder engine = super.onBind(intent);
        Binder b = new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                    throws RemoteException {
                return code == INTERFACE_TRANSACTION
                        ? super.onTransact(code, data, reply, flags)
                        : engine.transact(code, data, reply, flags);
            }
        };
        b.attachInterface(null, "org.andruna.ISpeech");
        return b;
    }

    @Override
    protected int onIsLanguageAvailable(String lang, String country, String variant) {
        return TextToSpeech.LANG_AVAILABLE;
    }

    @Override
    protected String[] onGetLanguage() {
        return new String[] {"eng", "USA", ""};
    }

    @Override
    protected int onLoadLanguage(String lang, String country, String variant) {
        return TextToSpeech.LANG_AVAILABLE;
    }

    @Override
    protected void onStop() {}

    @Override
    protected void onSynthesizeText(SynthesisRequest request, SynthesisCallback callback) {
        callback.start(16_000, AudioFormat.ENCODING_PCM_16BIT, 1);
        callback.audioAvailable(new byte[3200], 0, 3200);
        callback.done();
    }
}
