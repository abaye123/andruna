package org.andruna.server;

import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.IIntentReceiver;
import android.content.IIntentSender;
import android.content.Intent;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Process;
import android.os.RemoteException;
import android.util.Slog;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;

/**
 * The activity manager's pending intents (ADR 0097): the
 * {@link IIntentSender} tokens behind {@link PendingIntent}, kept with the
 * intent, its creator and its type, so the notification service reads the
 * activity a notification's content intent starts. Equal requests (type,
 * package, request code, the intent as {@link Intent#filterEquals}) get the
 * same token, with Android's {@code FLAG_NO_CREATE}, {@code
 * FLAG_CANCEL_CURRENT}, {@code FLAG_UPDATE_CURRENT} and {@code
 * FLAG_ONE_SHOT} rules.
 *
 * <p>Sending one (PendingIntent.send, sendIntentSender, the alarm
 * service) fills the sent intent into the stored one as Android's
 * PendingIntentRecord does (not into an immutable one), cancels a one-shot
 * one and hands it to the {@link Targets}: a broadcast is sent as its
 * creator, an activity or a service started (ADR 0104).
 */
public final class IntentSenders {
    private static final String TAG = "AndrunaIntentSenders";

    private final List<Sender> mSenders = new ArrayList<>();
    private volatile Targets mTargets;
    private final List<java.util.function.Consumer<Sender>> mListeners =
            new java.util.concurrent.CopyOnWriteArrayList<>();

    /** Where sent pending intents go (the activity manager). */
    public interface Targets {
        /** Sends {@code intent} as a broadcast of the pending intent's creator. */
        int broadcast(Sender s, Intent intent, String resolvedType, IIntentReceiver resultTo,
                String requiredPermission);

        /** Starts the activities {@code intents}, the last one on top, as the creator. */
        int startActivities(Sender s, Intent[] intents, String resolvedType, Caller by);

        /**
         * Starts the service {@code intent} names, as the pending intent's
         * creator (a foreground service too: there is no foreground state).
         */
        int startService(Sender s, Intent intent);

        /** The user clicked a notification of {@code packageName}, which sends its pending intent. */
        void clicked(String packageName);
    }

    public void setTargets(Targets t) {
        mTargets = t;
    }

    /**
     * {@code c} gets a pending intent that is gone (cancelled, or sent once)
     * or whose extras changed; it must not wait, nor take a lock of its own:
     * it may be called with this object's held.
     */
    public void addChangeListener(java.util.function.Consumer<Sender> c) {
        mListeners.add(c);
    }

    private void tell(Sender s) {
        mListeners.forEach(c -> c.accept(s));
    }

    /** Who sends a pending intent, and what it wants of the activity. */
    public static final class Caller {
        /** Its uid. */
        final int uid;
        /** The user did, with a click on a notification. */
        boolean user;
        /** {@code startIntentSenderForResult}: the activity, and the flags to change. */
        IBinder resultTo;
        String resultWho;
        int requestCode = -1;
        int flagsMask;
        int flagsValues;
        /**
         * The system gets the result ({@link ActivityTaskManagerService#answerTo}),
         * and the activity opens on the one the app {@link #uid} shows; or null.
         */
        ActivityTaskManagerService.ActivityRecord answer;

        Caller(int uid) {
            this.uid = uid;
        }
    }

    /** One pending intent. */
    public final class Sender extends IIntentSender.Stub {
        public final int type;
        public final String packageName;
        public final int uid;
        public final int requestCode;
        public final int flags;
        private Intent[] mIntents;
        private boolean mCanceled;
        /** See {@link #spend}. */
        private volatile boolean mSpent;

        Sender(int type, String packageName, int uid, int requestCode, Intent[] intents,
                int flags) {
            this.type = type;
            this.packageName = packageName;
            this.uid = uid;
            this.requestCode = requestCode;
            this.flags = flags;
            mIntents = intents;
        }

        /** The last intent (the one on top of those the pending intent starts). */
        public synchronized Intent intent() {
            return mIntents.length > 0 ? new Intent(mIntents[mIntents.length - 1]) : null;
        }

        synchronized Intent[] intents() {
            Intent[] out = new Intent[mIntents.length];
            for (int i = 0; i < out.length; i++) {
                out[i] = new Intent(mIntents[i]);
            }
            return out;
        }

        public synchronized boolean canceled() {
            return mCanceled;
        }

        /**
         * A one-shot one is about to be sent: it is not kept any more
         * ({@link #keep}), so what is on the disk before it is sent does not
         * bring it back.
         */
        boolean spend() {
            mSpent = (flags & PendingIntent.FLAG_ONE_SHOT) != 0;
            return mSpent;
        }

        synchronized void cancel() {
            mCanceled = true;
        }

        /**
         * This pending intent as it is now, which later requests of its
         * creator do not change; null when it is cancelled. No app has it.
         */
        synchronized Sender copy() {
            return mCanceled ? null
                    : new Sender(type, packageName, uid, requestCode, intents(), flags);
        }

        synchronized void updateExtras(Intent[] intents) {
            for (int i = 0; i < mIntents.length && i < intents.length; i++) {
                mIntents[i].replaceExtras(intents[i].getExtras());
            }
        }

        boolean sameKey(int t, String pkg, int code, Intent last) {
            Intent mine = intent();
            return type == t && packageName.equals(pkg) && requestCode == code && mine != null
                    && mine.filterEquals(last);
        }

        @Override
        public void send(int code, Intent intent, String resolvedType, IBinder whitelistToken,
                IIntentReceiver finishedReceiver, String requiredPermission, Bundle options) {
            dispatch(code, intent, resolvedType, finishedReceiver, requiredPermission,
                    new Caller(Binder.getCallingUid()));
        }

        /** Sends it for a service of the system (an alarm, a location). */
        public int dispatch(int code, Intent fillIn, String resolvedType,
                IIntentReceiver finishedReceiver, String requiredPermission) {
            return dispatch(code, fillIn, resolvedType, finishedReceiver, requiredPermission,
                    new Caller(Process.SYSTEM_UID));
        }

        /**
         * {@code by} sends this pending intent with the fill-in
         * {@code fillIn}; returns what PendingIntent.send turns into its
         * exception ({@link ActivityManager#START_CANCELED} for a cancelled
         * one).
         */
        int dispatch(int code, Intent fillIn, String resolvedType,
                IIntentReceiver finishedReceiver, String requiredPermission, Caller by) {
            Intent finalIntent;
            synchronized (this) {
                if (mCanceled) {
                    return ActivityManager.START_CANCELED;
                }
                finalIntent = intent();
                if (finalIntent == null) {
                    return ActivityManager.START_CANCELED;
                }
                if (fillIn != null && (flags & PendingIntent.FLAG_IMMUTABLE) == 0) {
                    finalIntent.fillIn(fillIn, flags);
                    // What an app may grant is for its own intents to say.
                    int mask = by.flagsMask & ~Intent.IMMUTABLE_FLAGS;
                    finalIntent.setFlags(finalIntent.getFlags() & ~mask
                            | by.flagsValues & mask);
                } else {
                    // Android uses the sender's resolved type only with its fill-in.
                    resolvedType = null;
                }
                if ((flags & PendingIntent.FLAG_ONE_SHOT) != 0) {
                    mCanceled = true;
                }
            }
            if ((flags & PendingIntent.FLAG_ONE_SHOT) != 0) {
                remove(this);
            }
            Targets t = mTargets;
            if (t == null) {
                return ActivityManager.START_CANCELED;
            }
            if (by.user) {
                t.clicked(packageName);
            }
            int r;
            switch (type) {
                case ActivityManager.INTENT_SENDER_BROADCAST:
                    // The result receiver gets the broadcast's final result.
                    return t.broadcast(this, finalIntent, resolvedType, finishedReceiver,
                            requiredPermission);
                case ActivityManager.INTENT_SENDER_ACTIVITY:
                    Intent[] all = intents();
                    all[all.length - 1] = finalIntent;
                    r = t.startActivities(this, all, resolvedType, by);
                    break;
                case ActivityManager.INTENT_SENDER_SERVICE:
                case ActivityManager.INTENT_SENDER_FOREGROUND_SERVICE:
                    r = t.startService(this, finalIntent);
                    break;
                default:
                    Missing.count(Binder.getCallingUid(), "activity.IIntentSender.send");
                    Slog.w(TAG, "pending intent of " + packageName + " (type " + type
                            + ") sent: not supported");
                    r = ActivityManager.START_CANCELED;
                    break;
            }
            if (finishedReceiver != null) {
                try {
                    finishedReceiver.performReceive(finalIntent, 0, null, null, false, false,
                            Packages.USER);
                } catch (RemoteException e) {
                    Slog.w(TAG, "the finished receiver of a pending intent is gone");
                }
            }
            return r;
        }
    }

    private synchronized void remove(Sender s) {
        mSenders.remove(s);
        tell(s);
    }

    /**
     * {@code package-reset}: the package's pending intents are cancelled
     * (Android cancels a stopped or removed package's PendingIntentRecords).
     */
    public java.util.Map<String, Integer> forgetPackage(String packageName) {
        List<Sender> gone = new ArrayList<>();
        synchronized (this) {
            for (Sender s : new ArrayList<>(mSenders)) {
                if (s.packageName.equals(packageName)) {
                    mSenders.remove(s);
                    gone.add(s);
                }
            }
        }
        for (Sender s : gone) {
            s.cancel();
            tell(s);
        }
        return java.util.Map.of("pending_intents", gone.size());
    }

    /**
     * {@code getIntentSenderWithFeature}: the token for a request, or null
     * ({@code FLAG_NO_CREATE} with none, or no intent).
     */
    public synchronized Sender get(int type, String packageName, int uid, int requestCode,
            Intent[] intents, int flags) {
        if (intents == null || intents.length == 0 || packageName == null) {
            return null;
        }
        Intent[] copies = new Intent[intents.length];
        for (int i = 0; i < intents.length; i++) {
            copies[i] = new Intent(Objects.requireNonNull(intents[i]));
        }
        Intent last = copies[copies.length - 1];
        Sender existing = null;
        for (Sender s : mSenders) {
            if (!s.canceled() && s.sameKey(type, packageName, requestCode, last)) {
                existing = s;
                break;
            }
        }
        if ((flags & PendingIntent.FLAG_NO_CREATE) != 0) {
            return existing;
        }
        if (existing != null) {
            if ((flags & PendingIntent.FLAG_CANCEL_CURRENT) != 0) {
                existing.cancel();
                remove(existing);
            } else {
                if ((flags & PendingIntent.FLAG_UPDATE_CURRENT) != 0) {
                    existing.updateExtras(copies);
                    tell(existing);
                }
                return existing;
            }
        }
        Sender s = new Sender(type, packageName, uid, requestCode, copies, flags);
        mSenders.add(s);
        return s;
    }

    /**
     * What {@code token} sends, to be kept for {@link #restore}; null when it
     * is cancelled or cannot be written.
     */
    static KeptIntent keep(IIntentSender token) {
        Sender s = of(token);
        if (s == null || s.canceled() || s.mSpent) {
            return null;
        }
        android.os.Parcel p = android.os.Parcel.obtain();
        try {
            p.writeTypedArray(s.intents(), 0);
            KeptIntent k = new KeptIntent(s.packageName, s.uid, s.type, s.requestCode, s.flags,
                    p.marshall());
            return k.fits() ? k : null;
        } catch (RuntimeException e) {
            // Parcel.marshall refuses Binders and file descriptors.
            return null;
        } finally {
            p.recycle();
        }
    }

    /**
     * The pending intent {@code k} as the apps get it again: its creator's,
     * which the caller checked is still installed with that uid. Null when it
     * cannot be read.
     */
    Sender restore(KeptIntent k) {
        android.os.Parcel p = android.os.Parcel.obtain();
        try {
            p.unmarshall(k.intents, 0, k.intents.length);
            p.setDataPosition(0);
            Intent[] intents = p.createTypedArray(Intent.CREATOR);
            // What the flags asked of an existing one is done.
            int flags = k.flags & ~(PendingIntent.FLAG_NO_CREATE
                    | PendingIntent.FLAG_CANCEL_CURRENT | PendingIntent.FLAG_UPDATE_CURRENT);
            return get(k.type, k.packageName, k.uid, k.requestCode, intents, flags);
        } catch (RuntimeException e) {
            android.util.Slog.w("AndrunaActivity",
                    "a kept intent of " + k.packageName + " is unreadable", e);
            return null;
        } finally {
            p.recycle();
        }
    }

    /** The sender behind a token of this process, or null. */
    public static Sender of(IIntentSender token) {
        return token instanceof Sender s ? s : null;
    }

    public synchronized void cancel(IIntentSender token, int callingUid) {
        Sender s = of(token);
        if (s == null) {
            return;
        }
        if (callingUid >= android.os.Process.FIRST_APPLICATION_UID && callingUid != s.uid) {
            throw new SecurityException("uid " + callingUid + " cannot cancel a pending intent of "
                    + s.packageName);
        }
        s.cancel();
        remove(s);
    }

    /** {@code getInfoForIntentSender}. */
    public static ActivityManager.PendingIntentInfo info(IIntentSender token) {
        Sender s = of(token);
        if (s == null) {
            return new ActivityManager.PendingIntentInfo(null, -1, false,
                    ActivityManager.INTENT_SENDER_UNKNOWN);
        }
        return new ActivityManager.PendingIntentInfo(s.packageName, s.uid,
                (s.flags & PendingIntent.FLAG_IMMUTABLE) != 0, s.type);
    }
}
