package org.andruna.server;

import android.app.IBinderSession;
import android.app.IServiceConnection;
import android.content.AttributionSource;
import android.content.AttributionSourceState;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;
import android.permission.IPermissionChecker;
import android.speech.IModelDownloadListener;
import android.speech.IRecognitionListener;
import android.speech.IRecognitionService;
import android.speech.IRecognitionServiceManagerCallback;
import android.speech.IRecognitionSupportCallback;
import android.speech.RecognitionService;
import android.speech.SpeechRecognizer;
import android.util.Slog;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * One {@code SpeechRecognizer} of an app at the recognition service of an app
 * (ADR 0285). It is bound for the asking app with what that may use: the
 * recogniser has the microphone while that app is in use, and not after.
 *
 * <p>The recogniser is told who asks by the system, never by the app. Both
 * need {@code RECORD_AUDIO}. It answers the listeners of this session only,
 * and only its own app may. The session ends with the app's
 * {@code destroy()} or its process. When the recogniser ends, who waits for a
 * result gets {@code ERROR_SERVER_DISCONNECTED}, and the next request binds
 * it again.
 *
 * <p>The calls to both apps are one-way and are made with the lock held, so
 * that they keep their order; binding is not.
 */
final class RecognitionSession extends IRecognitionService.Stub {
    private static final String TAG = SpeechRecognitionService.TAG;
    /** Until the service is bound; its process may have to start. */
    private static final long BIND_TIMEOUT_MS = 60_000;
    /** The listeners of one session that wait for a result. */
    private static final int MAX_LISTENERS = 10;
    /** The requests of one session that wait for the service. */
    private static final int MAX_WAITING = 32;

    /** Binds a service for an app. */
    interface Services {
        /** With BIND_INCLUDE_CAPABILITIES of the app {@code uid}. */
        boolean bind(ComponentName service, String action, int uid, String packageName,
                IServiceConnection conn);

        void unbind(IServiceConnection conn, int uid);
    }

    static final class Env {
        final Recognizers recognizers;
        final PermissionCheckerService checker;
        final Services services;
        final Handler handler;
        final Consumer<RecognitionSession> ended;

        Env(Recognizers recognizers, PermissionCheckerService checker, Services services,
                Handler handler, Consumer<RecognitionSession> ended) {
            this.recognizers = recognizers;
            this.checker = checker;
            this.services = services;
            this.handler = handler;
            this.ended = ended;
        }
    }

    /** A call to an app. */
    private interface Call {
        void run() throws RemoteException;
    }

    /** What waits for the service. */
    private interface Request {
        /** Needs the microphone; checked again when it had to wait. */
        default boolean records() {
            return false;
        }

        void send(IRecognitionService remote) throws RemoteException;

        /** The service did not come; {@code error} is SpeechRecognizer's. */
        default void failed(int error) throws RemoteException {}
    }

    /** One binding of the service, from bind to unbind. */
    private final class Binding extends IServiceConnection.Stub
            implements IBinder.DeathRecipient {
        final Runnable timeout = () -> lost(this, "is not bound");
        IBinder service;

        @Override
        public void connected(ComponentName name, IBinder service, IBinderSession session,
                boolean dead) {
            if (dead || service == null) {
                lost(this, "ended");
            } else if (service instanceof Binder) {
                // One of this process, which no app is.
                lost(this, "gave a binder that is not its own");
            } else {
                bound(this, service);
            }
        }

        @Override
        public void binderDied() {
            lost(this, "died");
        }
    }

    final int uid;
    private final Env mEnv;
    private final String mApp;
    private final ComponentName mService;
    private final IBinder mToken;
    private final IBinder.DeathRecipient mClientDeath = this::close;
    /** Those that wait for a result, by the app's listener. */
    private final Map<IBinder, Listener> mListeners = new HashMap<>();
    /** Who still has to get this session, or an error. */
    private final List<IRecognitionServiceManagerCallback> mCallbacks = new ArrayList<>();
    private final List<Request> mWaiting = new ArrayList<>();
    /** The recogniser's uid; another one after it was installed anew. */
    private int mServiceUid;
    /** Null when it is not bound; the next request binds it. */
    private Binding mBinding;
    /** Null until it is connected. */
    private IRecognitionService mRemote;
    /** The app has this session. */
    private boolean mGiven;
    private boolean mClosed;

    RecognitionSession(Env env, int uid, String app, ServiceInfo service, IBinder token) {
        mEnv = env;
        this.uid = uid;
        mApp = app;
        mService = new ComponentName(service.packageName, service.name);
        mServiceUid = service.applicationInfo.uid;
        mToken = token;
    }

    /**
     * What the app passed may be any binder, also one of this process,
     * which throws what it likes.
     */
    private static void tell(Call call) {
        try {
            call.run();
        } catch (RemoteException | RuntimeException e) {
            Slog.w(TAG, "a call to an app: " + e.getClass().getSimpleName());
        }
    }

    /**
     * Whether {@code i} is of another process, as everything an app passes
     * is. One of this process, say another session's listener, would run
     * here, under this session's lock.
     */
    static boolean foreign(IInterface i) {
        return i != null && !(i.asBinder() instanceof Binder);
    }

    static void error(IRecognitionServiceManagerCallback callback, int code) {
        tell(() -> callback.onError(code));
    }

    private static void error(IRecognitionListener listener, int code) {
        tell(() -> listener.onError(code));
    }

    /** Whether this is the session of that {@code SpeechRecognizer}. */
    boolean of(int uid, IBinder token, ComponentName service) {
        return this.uid == uid && mToken.equals(token) && mService.equals(service);
    }

    /** Before {@link #join}: the session ends with the app's process. */
    void start() {
        try {
            mToken.linkToDeath(mClientDeath, 0);
        } catch (RemoteException e) {
            close();
        }
    }

    /**
     * {@code callback} gets this session, once the service is bound; false
     * when it is closed. An app asks again while it has none yet.
     */
    boolean join(IRecognitionServiceManagerCallback callback) {
        synchronized (this) {
            if (mClosed) {
                return false;
            }
            if (mRemote != null) {
                tell(() -> callback.onSuccess(this));
                return true;
            }
            if (mCallbacks.size() >= MAX_WAITING) {
                error(callback, SpeechRecognizer.ERROR_TOO_MANY_REQUESTS);
                return true;
            }
            mCallbacks.add(callback);
        }
        bind();
        return true;
    }

    /** Binds the service if it is not. Not with the lock held. */
    private void bind() {
        Binding b = new Binding();
        synchronized (this) {
            if (mClosed || mBinding != null) {
                return;
            }
            mBinding = b;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            ServiceInfo now = mEnv.recognizers.usable(mService, uid);
            if (now == null) {
                lost(b, "is no recogniser for the app any more");
                return;
            }
            synchronized (this) {
                mServiceUid = now.applicationInfo.uid;
            }
            mEnv.handler.postDelayed(b.timeout, BIND_TIMEOUT_MS);
            if (!mEnv.services.bind(mService, RecognitionService.SERVICE_INTERFACE, uid, mApp,
                    b)) {
                lost(b, "cannot be bound");
            }
            boolean over;
            synchronized (this) {
                over = mBinding != b;
            }
            if (over) {
                // It ended before there was a binding to undo.
                mEnv.handler.removeCallbacks(b.timeout);
                mEnv.services.unbind(b, uid);
            }
        } catch (RuntimeException e) {
            Slog.w(TAG, "binding " + mService.flattenToShortString(), e);
            lost(b, "cannot be bound");
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    private void bound(Binding b, IBinder service) {
        boolean died = false;
        // The user may have left the app while its request waited.
        boolean mayRecord = appMayRecord();
        synchronized (this) {
            if (mBinding != b || b.service != null) {
                return;
            }
            b.service = service;
            try {
                service.linkToDeath(b, 0);
            } catch (RemoteException e) {
                died = true;
            }
            if (!died) {
                mEnv.handler.removeCallbacks(b.timeout);
                IRecognitionService remote = IRecognitionService.Stub.asInterface(service);
                mRemote = remote;
                mGiven |= !mCallbacks.isEmpty();
                for (IRecognitionServiceManagerCallback c : mCallbacks) {
                    tell(() -> c.onSuccess(this));
                }
                mCallbacks.clear();
                for (Request r : mWaiting) {
                    if (r.records() && !mayRecord) {
                        tell(() -> r.failed(SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS));
                    } else {
                        tell(() -> r.send(remote));
                    }
                }
                mWaiting.clear();
            }
        }
        if (died) {
            lost(b, "died");
        }
    }

    /** The service of {@code b} does not come, or is gone. */
    private void lost(Binding b, String why) {
        boolean useless;
        synchronized (this) {
            if (mBinding != b) {
                return;
            }
            Slog.w(TAG, mService.flattenToShortString() + " " + why);
            forget(SpeechRecognizer.ERROR_SERVER_DISCONNECTED);
            // The app has nothing to ask again with; nobody joins it any more.
            useless = !mGiven && !mClosed;
            mClosed |= useless;
        }
        try {
            release(b);
        } finally {
            if (useless) {
                AccountSession.unlink(mToken, mClientDeath);
                mEnv.ended.accept(this);
            }
        }
    }

    /**
     * The binding is no more; who waits for the recogniser gets
     * {@code error}, or nothing when it is 0. With the lock held.
     */
    private void forget(int error) {
        mBinding = null;
        mRemote = null;
        // Each is told once: a request finds its listener gone then.
        List<Listener> listeners = new ArrayList<>(mListeners.values());
        mListeners.clear();
        for (IRecognitionServiceManagerCallback c : mCallbacks) {
            error(c, SpeechRecognizer.ERROR_CLIENT);
        }
        mCallbacks.clear();
        if (error != 0) {
            for (Listener l : listeners) {
                error(l.to, error);
            }
            for (Request r : mWaiting) {
                tell(() -> r.failed(error));
            }
        }
        mWaiting.clear();
    }

    /** Undoes {@code b}. Not with the lock held. */
    private void release(Binding b) {
        mEnv.handler.removeCallbacks(b.timeout);
        IBinder service;
        synchronized (this) {
            service = b.service;
        }
        if (service != null) {
            AccountSession.unlink(service, b);
        }
        long ident = Binder.clearCallingIdentity();
        try {
            mEnv.services.unbind(b, uid);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
    }

    /** The app is gone or wants no more. */
    private void close() {
        Binding b;
        synchronized (this) {
            if (mClosed) {
                return;
            }
            mClosed = true;
            b = mBinding;
            IRecognitionService remote = mRemote;
            if (remote != null) {
                for (Listener l : mListeners.values()) {
                    tell(() -> remote.cancel(l, true));
                }
            }
            forget(0);
        }
        try {
            AccountSession.unlink(mToken, mClientDeath);
            if (b != null) {
                release(b);
            }
        } finally {
            mEnv.ended.accept(this);
        }
    }

    /** Sends {@code r} now, or once the service is bound. */
    private void request(Request r) {
        synchronized (this) {
            if (mClosed || mWaiting.size() >= MAX_WAITING) {
                tell(() -> r.failed(SpeechRecognizer.ERROR_CLIENT));
                return;
            }
            IRecognitionService remote = mRemote;
            if (remote != null) {
                tell(() -> r.send(remote));
                return;
            }
            mWaiting.add(r);
        }
        bind();
    }

    private boolean theirs() {
        return Binder.getCallingUid() == uid;
    }

    /** The app as the recogniser is told of it, whatever the app says of itself. */
    private AttributionSource caller() {
        return new AttributionSource.Builder(uid).setPackageName(mApp).build();
    }

    private static AttributionSourceState state(int uid, String packageName) {
        AttributionSourceState s = new AttributionSourceState();
        s.uid = uid;
        s.pid = -1;
        s.packageName = packageName;
        return s;
    }

    private boolean mayRecord(AttributionSourceState who) {
        return mEnv.checker.checkPermission(android.Manifest.permission.RECORD_AUDIO, who, null,
                false, false, false, -1) == IPermissionChecker.PERMISSION_GRANTED;
    }

    /** Whether the app may have the microphone now, which it may not in the background. */
    private boolean appMayRecord() {
        return mayRecord(state(uid, mApp));
    }

    @Override
    public void startListening(Intent intent, IRecognitionListener listener,
            AttributionSource source) {
        if (!theirs() || !foreign(listener) || intent == null) {
            return;
        }
        // As it is installed now: another uid after it was installed anew.
        // That the microphone is in use comes from the app.
        ServiceInfo service = mEnv.recognizers.usable(mService, uid);
        if (service == null) {
            error(listener, SpeechRecognizer.ERROR_CLIENT);
            return;
        }
        // Also when the app says that it brings its own audio: a recogniser
        // that does not know that extra opens the microphone.
        if (!appMayRecord() || Permissions.check(android.Manifest.permission.RECORD_AUDIO,
                service.applicationInfo.uid) != PackageManager.PERMISSION_GRANTED) {
            Slog.w(TAG, mApp + " or " + mService.getPackageName() + " may not record");
            error(listener, SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS);
            return;
        }
        Listener l = new Listener(listener);
        synchronized (this) {
            int refused = mClosed || mListeners.containsKey(listener.asBinder())
                    ? SpeechRecognizer.ERROR_CLIENT
                    : mListeners.size() >= MAX_LISTENERS
                            ? SpeechRecognizer.ERROR_TOO_MANY_REQUESTS : 0;
            if (refused != 0) {
                error(listener, refused);
                return;
            }
            mListeners.put(listener.asBinder(), l);
        }
        request(new Request() {
            @Override
            public boolean records() {
                return true;
            }

            @Override
            public void send(IRecognitionService remote) throws RemoteException {
                // Not when it was canceled meanwhile.
                if (l.current()) {
                    remote.startListening(intent, l, caller());
                }
            }

            @Override
            public void failed(int error) {
                if (l.over()) {
                    error(listener, error);
                }
            }
        });
    }

    @Override
    public void stopListening(IRecognitionListener listener) {
        if (!theirs() || !foreign(listener)) {
            return;
        }
        Listener l;
        synchronized (this) {
            l = mListeners.get(listener.asBinder());
        }
        if (l == null) {
            error(listener, SpeechRecognizer.ERROR_CLIENT);
            return;
        }
        request(remote -> {
            if (l.current()) {
                remote.stopListening(l);
            }
        });
    }

    @Override
    public void cancel(IRecognitionListener listener, boolean isShutdown) {
        if (!theirs()) {
            return;
        }
        synchronized (this) {
            Listener l = listener != null ? mListeners.remove(listener.asBinder()) : null;
            IRecognitionService remote = mRemote;
            if (l != null && remote != null) {
                tell(() -> remote.cancel(l, isShutdown));
            }
        }
        if (isShutdown) {
            close();
        }
    }

    @Override
    public void checkRecognitionSupport(Intent intent, AttributionSource source,
            IRecognitionSupportCallback callback) {
        if (!theirs() || intent == null || !foreign(callback)) {
            return;
        }
        request(new Request() {
            @Override
            public void send(IRecognitionService remote) throws RemoteException {
                remote.checkRecognitionSupport(intent, caller(), callback);
            }

            @Override
            public void failed(int error) throws RemoteException {
                callback.onError(error);
            }
        });
    }

    @Override
    public void triggerModelDownload(Intent intent, AttributionSource source,
            IModelDownloadListener listener) {
        if (!theirs() || intent == null || (listener != null && !foreign(listener))) {
            return;
        }
        request(new Request() {
            @Override
            public void send(IRecognitionService remote) throws RemoteException {
                remote.triggerModelDownload(intent, caller(), listener);
            }

            @Override
            public void failed(int error) throws RemoteException {
                if (listener != null) {
                    listener.onError(error);
                }
            }
        });
    }

    /** What the recogniser says goes to the app until the result or an error. */
    private final class Listener extends IRecognitionListener.Stub {
        final IRecognitionListener to;

        Listener(IRecognitionListener to) {
            this.to = to;
        }

        /** Ends it; false when it had ended. */
        boolean over() {
            synchronized (RecognitionSession.this) {
                return mListeners.remove(to.asBinder(), this);
            }
        }

        boolean current() {
            synchronized (RecognitionSession.this) {
                return mListeners.get(to.asBinder()) == this;
            }
        }

        private boolean waits() {
            synchronized (RecognitionSession.this) {
                return Binder.getCallingUid() == mServiceUid && current();
            }
        }

        /**
         * {@link #waits}, for what was said. The recogniser may hear for
         * others too: an app that may not have the microphone any more, as
         * one in the background, gets an error in place of it.
         */
        private boolean hears() {
            if (!waits()) {
                return false;
            }
            if (appMayRecord()) {
                return true;
            }
            synchronized (RecognitionSession.this) {
                IRecognitionService remote = mRemote;
                if (over()) {
                    if (remote != null) {
                        tell(() -> remote.cancel(this, false));
                    }
                    error(to, SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS);
                }
            }
            return false;
        }

        @Override
        public void onReadyForSpeech(Bundle params) throws RemoteException {
            if (waits()) {
                to.onReadyForSpeech(params);
            }
        }

        @Override
        public void onBeginningOfSpeech() throws RemoteException {
            if (waits()) {
                to.onBeginningOfSpeech();
            }
        }

        @Override
        public void onRmsChanged(float rmsdB) throws RemoteException {
            if (waits()) {
                to.onRmsChanged(rmsdB);
            }
        }

        @Override
        public void onBufferReceived(byte[] buffer) throws RemoteException {
            if (hears()) {
                to.onBufferReceived(buffer);
            }
        }

        @Override
        public void onEndOfSpeech() throws RemoteException {
            if (waits()) {
                to.onEndOfSpeech();
            }
        }

        @Override
        public void onError(int error) throws RemoteException {
            if (waits() && over()) {
                to.onError(error);
            }
        }

        @Override
        public void onResults(Bundle results) throws RemoteException {
            if (hears() && over()) {
                to.onResults(results);
            }
        }

        @Override
        public void onPartialResults(Bundle results) throws RemoteException {
            if (hears()) {
                to.onPartialResults(results);
            }
        }

        @Override
        public void onSegmentResults(Bundle results) throws RemoteException {
            if (hears()) {
                to.onSegmentResults(results);
            }
        }

        @Override
        public void onEndOfSegmentedSession() throws RemoteException {
            if (waits() && over()) {
                to.onEndOfSegmentedSession();
            }
        }

        @Override
        public void onLanguageDetection(Bundle results) throws RemoteException {
            if (hears()) {
                to.onLanguageDetection(results);
            }
        }

        @Override
        public void onEvent(int eventType, Bundle params) throws RemoteException {
            if (hears()) {
                to.onEvent(eventType, params);
            }
        }
    }
}
