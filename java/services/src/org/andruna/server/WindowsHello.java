package org.andruna.server;

import android.os.Binder;
import android.os.SystemClock;
import android.util.Slog;

import java.io.IOException;

/**
 * The system server's side of Windows Hello (ADR 0169): sysd's answers to
 * HELLO_STATUS (cached briefly, as callers ask often) and HELLO_VERIFY.
 * Used by the {@code auth}, {@code trust} and gatekeeper services.
 */
public final class WindowsHello {
    private static final String TAG = "AndrunaHello";
    /** How long a HELLO_STATE answer is reused. */
    private static final long STATUS_TTL_MS = 2_000;

    private final Control mControl;
    private final Object mLock = new Object();
    private BrokerCodec.Message mState;
    private long mStateAt;
    /** elapsedRealtime of the last verification in this system server, or -1. */
    private volatile long mLastVerified = -1;
    /** The last secure user id sysd gave, for moments it cannot be asked. */
    private volatile long mLastSecureUserId;

    public WindowsHello(Control control) {
        mControl = control;
    }

    /**
     * The calling app, or the system itself ({@code android}) for a caller
     * without a package: the state is the PC's, the same for every caller.
     */
    BrokerCodec.Caller caller() {
        try {
            return Broker.caller(mControl, null);
        } catch (SecurityException e) {
            return new BrokerCodec.Caller(Binder.getCallingUid(), "android");
        }
    }

    /**
     * Windows Hello's state; a state that is UNKNOWN (unavailable for now)
     * when sysd cannot be asked.
     */
    public BrokerCodec.Message state() {
        synchronized (mLock) {
            if (mState != null && SystemClock.elapsedRealtime() - mStateAt < STATUS_TTL_MS) {
                return mState;
            }
        }
        BrokerCodec.Message s = ask();
        synchronized (mLock) {
            if (s.availability != BrokerCodec.HELLO_UNKNOWN) {
                mState = s;
                mStateAt = SystemClock.elapsedRealtime();
            }
        }
        return s;
    }

    private BrokerCodec.Message ask() {
        BrokerCodec.Message unknown = new BrokerCodec.Message();
        unknown.kind = BrokerCodec.HELLO_STATE;
        unknown.availability = BrokerCodec.HELLO_UNKNOWN;
        Broker b = Broker.get(5_000);
        if (b == null) {
            return unknown;
        }
        try {
            BrokerCodec.Message r = b.call(
                    BrokerCodec.call(BrokerCodec.HELLO_STATUS, caller()), Broker.CALL_TIMEOUT_MS);
            if (r != null && r.kind == BrokerCodec.HELLO_STATE) {
                return r;
            }
        } catch (IOException e) {
            Slog.w(TAG, "Windows Hello status: " + e.getMessage());
        }
        return unknown;
    }

    public BiometricRules.State rulesState() {
        BrokerCodec.Message s = state();
        return new BiometricRules.State(s.availability, s.sensors, s.enrolled);
    }

    /** Windows Hello can verify the user: the device is secure. */
    public boolean secure() {
        return state().availability == BrokerCodec.HELLO_AVAILABLE;
    }

    /**
     * The user's secure id: 0 without a Windows Hello PIN (sysd decides);
     * the last known one while sysd cannot be asked
     * ({@link BiometricRules#secureUserId}).
     */
    public long secureUserId() {
        BrokerCodec.Message s = state();
        long sid = BiometricRules.secureUserId(s.availability, s.secureUserId, mLastSecureUserId);
        if (sid != 0) {
            mLastSecureUserId = sid;
        }
        return sid;
    }

    /**
     * Shows Windows Hello's dialog over {@code caller}'s window and waits for
     * the user (no time limit: the user answers or the app cancels); the
     * outcome code.
     */
    public int verify(BrokerCodec.Caller caller, long request, String message, long challenge) {
        Broker b = Broker.get(5_000);
        if (b == null) {
            return BrokerCodec.HELLO_FAILED;
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.HELLO_VERIFY, caller);
        m.request = request;
        m.name = message;
        m.challenge = challenge;
        try {
            BrokerCodec.Message r = b.call(m, 0);
            if (r == null || r.kind != BrokerCodec.HELLO_RESULT) {
                return BrokerCodec.HELLO_FAILED;
            }
            if (r.outcome == BrokerCodec.HELLO_VERIFIED) {
                mLastVerified = SystemClock.elapsedRealtime();
            }
            return r.outcome;
        } catch (IOException e) {
            Slog.w(TAG, "Windows Hello verification: " + e.getMessage());
            return BrokerCodec.HELLO_FAILED;
        }
    }

    /** Cancels {@code caller}'s verification {@code request}. */
    public void cancel(BrokerCodec.Caller caller, long request) {
        Broker b = Broker.get(5_000);
        if (b == null) {
            return;
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.HELLO_CANCEL, caller);
        m.request = request;
        try {
            b.call(m, Broker.CALL_TIMEOUT_MS);
        } catch (IOException e) {
            Slog.w(TAG, "Windows Hello cancel: " + e.getMessage());
        }
    }

    /** elapsedRealtime of the last verification, or -1. */
    public long lastVerified() {
        return mLastVerified;
    }
}
