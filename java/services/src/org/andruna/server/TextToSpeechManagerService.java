package org.andruna.server;

import android.app.IBinderSession;
import android.app.IServiceConnection;
import android.content.ComponentName;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.speech.tts.ITextToSpeechManager;
import android.speech.tts.ITextToSpeechSession;
import android.speech.tts.ITextToSpeechSessionCallback;
import android.speech.tts.TextToSpeech;
import android.system.ErrnoException;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedITextToSpeechManager;

import java.io.FileDescriptor;
import java.io.IOException;
import java.util.List;
import java.util.Locale;

/**
 * {@code texttospeech} (ADR 0239): connects each {@code TextToSpeech} to
 * the engine it asks for, as Android's TextToSpeechManagerService.
 *
 * <p>The system's engine ({@link SpeechPackage}) is the voices installed in
 * Windows. Its engine code runs in the app's own process
 * (android.speech.tts.AndrunaSpeechService,
 * patches/frameworks/base/0013), so queues, events, audio attributes and
 * files are Android's own code and no app waits for another's speech. What
 * that code cannot know in the app's AppContainer it asks {@link Voices}
 * here: which voices there are, and the sound of an utterance, which sysd
 * synthesizes with Windows and sends to the app directly over a pipe.
 *
 * <p>An engine installed as an Android app is bound as its service, for as
 * long as the app keeps its session.
 *
 * <p>What is spoken is never logged.
 */
public final class TextToSpeechManagerService extends UnsupportedITextToSpeechManager {
    public static final String NAME = "texttospeech";
    private static final String TAG = "AndrunaSpeech";

    /** How an app's engine is bound (the activity manager's part). */
    interface Engines {
        /** Binds the engine's service for the app; false when there is none. */
        boolean bind(Intent service, IServiceConnection conn, int uid, String packageName);

        void unbind(IServiceConnection conn, int uid);
    }

    /** How long the list of voices is taken to be current. */
    private static final long FRESH_MS = 3000;
    /** How long a failed list is not asked for again. */
    private static final long RETRY_MS = 1000;
    /** How long sysd may take to answer. */
    private static final long TIMEOUT_MS = 5000;
    /** Linux's {@code O_PATH} (not in {@code OsConstants}). */
    private static final int O_PATH = 010000000;

    private final Control mControl;
    private final Coverage mCoverage;
    private final Voices mVoices = new Voices();
    private volatile Engines mEngines;

    private final Object mLock = new Object();
    private SpeechVoices mList = new SpeechVoices(List.of(), "");
    private long mAskAgainAt = Long.MIN_VALUE;

    public TextToSpeechManagerService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), ITextToSpeechManager.Stub.class);
    }

    void setEngines(Engines engines) {
        mEngines = engines;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    // --- sessions ------------------------------------------------------------------

    /** Oneway, as Android's: the answer goes to {@code callback}. */
    @Override
    public void createSession(String engine, ITextToSpeechSessionCallback callback) {
        if (callback == null) {
            return;
        }
        int uid = Binder.getCallingUid();
        try {
            if (engine == null) {
                callback.onError("Engine cannot be null");
            } else if (SpeechPackage.NAME.equals(engine)) {
                // Nothing here belongs to the session.
                callback.onConnected(new ITextToSpeechSession.Stub() {
                    @Override
                    public void disconnect() {}
                }, mVoices);
            } else {
                String pkg = Broker.caller(mControl, null).packageName;
                Engines engines = mEngines;
                Session s = new Session(callback, uid, engines);
                Intent i = new Intent(TextToSpeech.Engine.INTENT_ACTION_TTS_SERVICE)
                        .setPackage(engine);
                if (engines == null || !s.start(i, pkg)) {
                    callback.onError("Failed creating TTS session");
                }
            }
        } catch (RemoteException e) {
            Slog.i(TAG, "a client of text to speech is gone");
        }
    }

    /** An app's session with an engine that is an Android app. */
    private static final class Session extends IServiceConnection.Stub
            implements IBinder.DeathRecipient {
        private final ITextToSpeechSessionCallback mCallback;
        private final int mUid;
        private final Engines mEngines;
        private boolean mConnected;
        private boolean mEnded;

        Session(ITextToSpeechSessionCallback callback, int uid, Engines engines) {
            mCallback = callback;
            mUid = uid;
            mEngines = engines;
        }

        boolean start(Intent service, String pkg) throws RemoteException {
            mCallback.asBinder().linkToDeath(this, 0);
            if (mEngines.bind(service, this, mUid, pkg)) {
                return true;
            }
            mCallback.asBinder().unlinkToDeath(this, 0);
            return false;
        }

        @Override
        public void connected(ComponentName name, IBinder service,
                IBinderSession binderSession, boolean dead) throws RemoteException {
            boolean before;
            synchronized (this) {
                if (mEnded) {
                    return;
                }
                before = mConnected;
                mConnected |= service != null;
            }
            if (service != null) {
                mCallback.onConnected(new ITextToSpeechSession.Stub() {
                    @Override
                    public void disconnect() {
                        end();
                    }
                }, service);
            } else {
                if (before) {
                    mCallback.onDisconnected();
                } else {
                    // Its process did not start, or it gave no binder; the
                    // app's onInit gets ERROR.
                    mCallback.onError("Failed creating TTS session");
                }
                end();
            }
        }

        @Override
        public void binderDied() {
            end();
        }

        private void end() {
            synchronized (this) {
                if (mEnded) {
                    return;
                }
                mEnded = true;
            }
            mCallback.asBinder().unlinkToDeath(this, 0);
            mEngines.unbind(this, mUid);
        }
    }

    // --- Windows' voices -----------------------------------------------------------

    private static SpeechWire.Response ask(BrokerCodec.Caller caller, byte[] request)
            throws IOException {
        Broker b = Broker.get(TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.SPEECH, caller);
        m.data = request;
        try {
            return SpeechWire.decodeResponse(b.call(m, TIMEOUT_MS).data);
        } catch (SpeechWire.DecodeException e) {
            throw new IOException(e);
        }
    }

    /**
     * The voices installed now, or a few seconds ago. When sysd cannot
     * tell, those last known. One caller asks at a time; the others wait
     * for its answer, at most as long as sysd may take.
     */
    SpeechVoices voices() {
        synchronized (mLock) {
            if (SystemClock.uptimeMillis() < mAskAgainAt) {
                return mList;
            }
            long next = RETRY_MS;
            try {
                SpeechWire.Response r = ask(new BrokerCodec.Caller(Process.SYSTEM_UID,
                        Packages.FRAMEWORK), SpeechWire.voices());
                if (r.kind == SpeechWire.VOICES) {
                    mList = new SpeechVoices(r.voices, r.defaultVoice);
                    next = FRESH_MS;
                } else {
                    Slog.w(TAG, "Windows gives no list of voices");
                }
            } catch (IOException | RuntimeException e) {
                Slog.w(TAG, "cannot ask for the voices: " + e.getMessage());
            }
            mAskAgainAt = SystemClock.uptimeMillis() + next;
            return mList;
        }
    }

    /**
     * What {@code ACTION_CHECK_TTS_DATA} returns: PASS when there is a
     * voice, with the languages that have one and those Windows could
     * install one for.
     */
    Intent checkData() {
        SpeechVoices v = voices();
        return new Intent()
                .putStringArrayListExtra(TextToSpeech.Engine.EXTRA_AVAILABLE_VOICES,
                        v.availableData())
                .putStringArrayListExtra(TextToSpeech.Engine.EXTRA_UNAVAILABLE_VOICES,
                        v.unavailableData());
    }

    int checkResult() {
        return voices().voices.isEmpty() ? TextToSpeech.Engine.CHECK_VOICE_DATA_FAIL
                : TextToSpeech.Engine.CHECK_VOICE_DATA_PASS;
    }

    /**
     * What the engine in an app's process asks; the codes and parcels are
     * those of android.speech.tts.AndrunaSpeechService.
     */
    private final class Voices extends Binder {
        private static final String DESCRIPTOR = "org.andruna.ISpeech";
        private static final int AVAILABLE = FIRST_CALL_TRANSACTION;
        private static final int DEFAULT_VOICE = FIRST_CALL_TRANSACTION + 1;
        private static final int VOICES = FIRST_CALL_TRANSACTION + 2;
        private static final int SYNTHESIZE = FIRST_CALL_TRANSACTION + 3;
        /**
         * SYNTHESIZE's answer when the app has as many utterances running
         * as it may: the engine asks again. No status of TextToSpeech.
         */
        private static final int BUSY = 1;

        Voices() {
            attachInterface(null, DESCRIPTOR);
        }

        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (code < AVAILABLE || code > SYNTHESIZE) {
                return super.onTransact(code, data, reply, flags);
            }
            data.enforceInterface(DESCRIPTOR);
            switch (code) {
                case AVAILABLE -> {
                    int a = voices().availability(data.readString(), data.readString());
                    reply.writeNoException();
                    reply.writeInt(a);
                }
                case DEFAULT_VOICE -> {
                    SpeechVoices.Voice v = voices().forLanguage(data.readString(),
                            data.readString(), Locale.getDefault());
                    reply.writeNoException();
                    reply.writeString(v != null ? v.name : null);
                }
                case VOICES -> {
                    List<SpeechVoices.Voice> l = voices().voices;
                    reply.writeNoException();
                    reply.writeInt(l.size());
                    for (SpeechVoices.Voice v : l) {
                        reply.writeString(v.name);
                        reply.writeString(v.locale.toLanguageTag());
                    }
                }
                default -> synthesize(data, reply);
            }
            return true;
        }

        /**
         * Name of the voice (empty: the language's), language, country,
         * text, rate, pitch; answers a TextToSpeech error or BUSY, or
         * SUCCESS and the pipe the speech arrives on.
         */
        private void synthesize(Parcel data, Parcel reply) {
            BrokerCodec.Caller caller = Broker.caller(mControl, null);
            String name = data.readString();
            String lang = data.readString();
            String country = data.readString();
            String text = data.readString();
            int rate = data.readInt();
            int pitch = data.readInt();
            if (text == null || text.length() > TextToSpeech.getMaxSpeechInputLength()) {
                error(reply, TextToSpeech.ERROR_INVALID_REQUEST);
                return;
            }
            SpeechVoices all = voices();
            SpeechVoices.Voice v = name != null && !name.isEmpty() ? all.named(name)
                    : all.forLanguage(lang, country, Locale.getDefault());
            if (v == null) {
                error(reply, TextToSpeech.ERROR_NOT_INSTALLED_YET);
                return;
            }
            try {
                SpeechWire.Response r = ask(caller, SpeechWire.speak(v.id, text, rate, pitch));
                if (r.kind == SpeechWire.BUSY) {
                    error(reply, BUSY);
                    return;
                }
                if (r.kind != SpeechWire.SPEAKING) {
                    Slog.w(TAG, "no speech for " + caller.packageName + ": " + r.kind);
                    error(reply, r.kind == SpeechWire.NO_VOICE
                            ? TextToSpeech.ERROR_NOT_INSTALLED_YET : TextToSpeech.ERROR_SERVICE);
                    return;
                }
                // Only to pass on: this process never reads the pipe.
                FileDescriptor fd = Broker.openHandle(r.handle, O_PATH);
                try {
                    reply.writeNoException();
                    reply.writeInt(TextToSpeech.SUCCESS);
                    reply.writeFileDescriptor(fd);
                } finally {
                    android.system.Os.close(fd);
                }
            } catch (IOException | ErrnoException e) {
                Slog.w(TAG, "no speech for " + caller.packageName + ": " + e.getMessage());
                reply.setDataSize(0);
                error(reply, TextToSpeech.ERROR_SERVICE);
            }
        }

        private void error(Parcel reply, int error) {
            reply.writeNoException();
            reply.writeInt(error);
        }
    }
}
