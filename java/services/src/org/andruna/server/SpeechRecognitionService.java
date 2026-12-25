package org.andruna.server;

import android.content.ComponentName;
import android.content.pm.ServiceInfo;
import android.os.Binder;
import android.os.Handler;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.speech.IRecognitionServiceManager;
import android.speech.IRecognitionServiceManagerCallback;
import android.speech.SpeechRecognizer;
import android.util.Slog;

import java.util.ArrayList;
import java.util.List;

import org.andruna.server.gen.UnsupportedIRecognitionServiceManager;

/**
 * {@code speech_recognition}: connects an app's {@code SpeechRecognizer} to
 * the recognition service of an installed app (ADR 0285), as Android's
 * SpeechRecognitionManagerService. Each {@link RecognitionSession} stands
 * between the two.
 *
 * <p>There is no on-device recogniser: that variant, as a component that is
 * no recogniser for this app, gets {@code ERROR_CLIENT}.
 * {@code setTemporaryComponent} is refused: no app holds
 * {@code MANAGE_SPEECH_RECOGNITION}.
 */
public final class SpeechRecognitionService extends UnsupportedIRecognitionServiceManager {
    public static final String NAME = "speech_recognition";
    static final String TAG = "AndrunaSpeech";
    /** As on Android. */
    static final int MAX_SESSIONS = 10;

    private final Control mControl;
    private final Recognizers mRecognizers;
    private final RecognitionSession.Env mEnv;
    private final Coverage mCoverage;
    private final List<RecognitionSession> mSessions = new ArrayList<>();

    SpeechRecognitionService(Control control, Recognizers recognizers,
            PermissionCheckerService checker, RecognitionSession.Services services,
            Handler handler) {
        mControl = control;
        mRecognizers = recognizers;
        mEnv = new RecognitionSession.Env(recognizers, checker, services, handler,
                this::ended);
        mCoverage = new Coverage(NAME, getClass(), IRecognitionServiceManager.Stub.class);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    @Override
    public void createSession(ComponentName component, IBinder clientToken, boolean onDevice,
            IRecognitionServiceManagerCallback callback) {
        int uid = Binder.getCallingUid();
        String app = Broker.callingPackage(mControl);
        if (!RecognitionSession.foreign(callback)) {
            return;
        }
        // A token of this process would never die.
        ServiceInfo service = onDevice || component == null || clientToken == null
                || clientToken instanceof Binder ? null
                : mRecognizers.usable(component, uid);
        if (service == null) {
            Slog.w(TAG, app + ": no speech recogniser"
                    + (component != null ? " " + component.flattenToShortString() : ""));
            RecognitionSession.error(callback, SpeechRecognizer.ERROR_CLIENT);
            return;
        }
        // A SpeechRecognizer asks for each call until it has its session.
        RecognitionSession session = null;
        boolean first = false;
        synchronized (mSessions) {
            int own = 0;
            for (RecognitionSession s : mSessions) {
                own += s.uid == uid ? 1 : 0;
                session = s.of(uid, clientToken, component) ? s : session;
            }
            if (session == null && own < MAX_SESSIONS) {
                session = new RecognitionSession(mEnv, uid, app, service, clientToken);
                mSessions.add(session);
                first = true;
            }
        }
        if (session == null) {
            Slog.w(TAG, app + " has too many speech recognition sessions");
            RecognitionSession.error(callback, SpeechRecognizer.ERROR_TOO_MANY_REQUESTS);
            return;
        }
        if (first) {
            session.start();
        }
        if (!session.join(callback)) {
            // It ended just now.
            RecognitionSession.error(callback, SpeechRecognizer.ERROR_CLIENT);
        }
    }

    private void ended(RecognitionSession session) {
        synchronized (mSessions) {
            mSessions.remove(session);
        }
    }

    @Override
    public void setTemporaryComponent(ComponentName component) {
        throw new SecurityException("setTemporaryComponent needs MANAGE_SPEECH_RECOGNITION");
    }
}
