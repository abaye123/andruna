package org.andruna.server;

import android.app.ActivityManager;
import android.app.AlarmManager;
import android.app.IAlarmCompleteListener;
import android.app.IAlarmListener;
import android.app.IAlarmManager;
import android.app.PendingIntent;
import android.content.IIntentSender;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.os.WorkSource;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIAlarmManager;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CountDownLatch;

/**
 * {@code alarm} (ADR 0105): AlarmManager's alarms, delivered by the system
 * server while it runs. PendingIntent alarms are kept in the
 * {@link AlarmStore} across its runs, and sysd is told when the next one
 * that starts Andruna is due ({@code @andruna alarms}, ADR 0234): sysd or
 * Windows then starts the system server, which delivers it.
 *
 * <p>Implemented: set (every type; exact, windowed, inexact and repeating
 * alarms; alarm clocks; PendingIntent and listener alarms), remove,
 * removeAll (the caller's own package), getNextAlarmClock,
 * canScheduleExactAlarms and hasScheduleExactAlarm by Android's rules
 * ({@link ExactAlarms}), getNextWakeFromIdleTime. A PendingIntent alarm is
 * sent as its creator with EXTRA_ALARM_COUNT, as AlarmManagerService
 * does; a listener alarm calls the app's listener.
 *
 * <p>What Android does differently:
 *
 * <ul>
 *   <li>An alarm is delivered at the start of its window (Android may
 *       batch an inexact alarm anywhere in it; the start is the earliest
 *       time it allows).</li>
 *   <li>No wakeups: a {@code _WAKEUP} alarm does not wake a sleeping PC.
 *       An alarm that came due while the PC slept is delivered when the
 *       system server runs again (a repeating one once, with the missed
 *       count), as Android delivers non-wakeup alarms after the device
 *       wakes.</li>
 *   <li>PendingIntent alarms stay when Andruna stops and when the PC
 *       restarts (Android drops them at a reboot, after which apps set
 *       them again). While Andruna is stopped, a {@code _WAKEUP} alarm
 *       starts it and others wait until it runs. An alarm whose intent
 *       holds a Binder or a file cannot be kept.</li>
 *   <li>No idle (doze) restrictions or quotas: allow-while-idle alarms are
 *       ordinary ones.</li>
 *   <li>setTime and setTimeZone are refused (they need SET_TIME and
 *       SET_TIME_ZONE, which no app gets).</li>
 * </ul>
 */
public final class AlarmManagerService extends UnsupportedIAlarmManager {
    public static final String NAME = "alarm";
    private static final String TAG = "AndrunaAlarmManager";

    private final Control mControl;
    private final Packages mPackages;
    private final Coverage mCoverage;
    private final AlarmQueue<IBinder> mQueue = new AlarmQueue<>(new AlarmQueue.Clock() {
        @Override
        public long elapsed() {
            return SystemClock.elapsedRealtime();
        }

        @Override
        public long wall() {
            return System.currentTimeMillis();
        }
    });
    private final Object mWake = new Object();
    private final IntentSenders mSenders;
    private final AlarmStore mStore;
    /** Open once the kept alarms are back in the queue. */
    private final CountDownLatch mRestored = new CountDownLatch(1);
    /** Packages forgotten before that; guarded by itself. */
    private final Set<String> mForgotten = new HashSet<>();
    /** The last {@code alarms} line; the delivery thread's. */
    private String mTold = "";

    /** What delivery needs. */
    private static final class Payload {
        /** The pending intent's token. */
        final IIntentSender operation;
        final IAlarmListener listener;
        final String tag;

        Payload(IIntentSender operation, IAlarmListener listener, String tag) {
            this.operation = operation;
            this.listener = listener;
            this.tag = tag;
        }
    }

    AlarmManagerService(Control control, Packages packages, IntentSenders senders,
            AlarmStore store) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mPackages = packages;
        mSenders = senders;
        mStore = store;
        senders.setChangeListener(this::senderChanged);
        mCoverage = new Coverage(NAME, getClass(), IAlarmManager.Stub.class);
    }

    /**
     * Restores the kept alarms and starts delivering. Once every service is
     * registered: a due alarm is sent at once.
     */
    void start() {
        Thread t = new Thread(this::run, "alarms");
        t.setDaemon(true);
        t.start();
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

    private int targetSdk(String pkg) {
        ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
        return ai != null ? ai.targetSdkVersion : 0;
    }

    private boolean requests(String pkg, String permission) {
        PackageInfo pi = mPackages.packageInfo(pkg, PackageManager.GET_PERMISSIONS);
        if (pi == null || pi.requestedPermissions == null) {
            return false;
        }
        for (String p : pi.requestedPermissions) {
            if (permission.equals(p)) {
                return true;
            }
        }
        return false;
    }

    private boolean exactAllowed(String pkg, int uid) {
        boolean system = uid < Process.FIRST_APPLICATION_UID;
        boolean schedule = requests(pkg, android.Manifest.permission.SCHEDULE_EXACT_ALARM);
        boolean scheduleGranted = Permissions.check(
                android.Manifest.permission.SCHEDULE_EXACT_ALARM, uid)
                == PackageManager.PERMISSION_GRANTED;
        boolean useExact = requests(pkg, android.Manifest.permission.USE_EXACT_ALARM)
                && Permissions.check(android.Manifest.permission.USE_EXACT_ALARM, uid)
                == PackageManager.PERMISSION_GRANTED;
        return ExactAlarms.allowed(system, targetSdk(pkg), schedule, scheduleGranted, useExact);
    }

    @Override
    public void set(String callingPackage, int type, long triggerAtTime, long windowLength,
            long interval, int flags, PendingIntent operation, IAlarmListener listener,
            String listenerTag, WorkSource workSource, AlarmManager.AlarmClockInfo alarmClock) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, callingPackage);
        if ((operation == null) == (listener == null)) {
            throw new IllegalArgumentException("Alarm needs exactly one of a PendingIntent and"
                    + " a listener");
        }
        if (interval != 0 && listener != null) {
            throw new IllegalArgumentException("Repeating alarms cannot use AlarmReceivers");
        }
        if (workSource != null) {
            throw new SecurityException("AlarmManager.set with a WorkSource needs"
                    + " UPDATE_DEVICE_STATS");
        }
        if (alarmClock != null) {
            windowLength = 0;
        }
        boolean exact = windowLength == 0;
        boolean system = uid < Process.FIRST_APPLICATION_UID;
        if (!system && ExactAlarms.needsPermission(targetSdk(callingPackage), exact,
                listener != null) && !exactAllowed(callingPackage, uid)) {
            throw new SecurityException("Caller " + callingPackage + " needs to hold "
                    + android.Manifest.permission.SCHEDULE_EXACT_ALARM + " or "
                    + android.Manifest.permission.USE_EXACT_ALARM + " to set exact alarms.");
        }
        IBinder key = operation != null ? operation.getTarget().asBinder() : listener.asBinder();
        // One that cannot be kept does not start Andruna either.
        boolean kept = operation != null && sent(operation.getTarget()) != null;
        awaitRestored();
        AlarmQueue.Alarm<IBinder> a;
        synchronized (mQueue) {
            a = mQueue.set(key, callingPackage, uid, type, triggerAtTime, interval, system,
                    new Payload(operation != null ? operation.getTarget() : null, listener,
                            listenerTag), alarmClock);
            if (kept && a.wakeup()) {
                boolean onTime = exact || (flags & (AlarmManager.FLAG_ALLOW_WHILE_IDLE
                        | AlarmManager.FLAG_ALLOW_WHILE_IDLE_COMPAT)) != 0;
                a.start = onTime ? AlarmQueue.Start.ON_TIME : AlarmQueue.Start.LATER;
            }
        }
        if (listener != null) {
            try {
                key.linkToDeath(() -> mQueue.remove(key), 0);
            } catch (RemoteException e) {
                mQueue.remove(key);
                return;
            }
        }
        Slog.i(TAG, callingPackage + ": alarm type " + type + " in "
                + (a.rtc() ? a.when - System.currentTimeMillis()
                        : a.when - SystemClock.elapsedRealtime()) + " ms"
                + (interval > 0 ? ", every " + a.interval + " ms" : "")
                + (exact ? ", exact" : "") + (listener != null ? ", listener" : ""));
        changed();
    }

    /**
     * A pending intent was cancelled, and its alarm with it (Android's
     * rule), or has other extras, which are kept.
     */
    private void senderChanged(IntentSenders.Sender s) {
        boolean ours = false;
        for (AlarmQueue.Alarm<IBinder> a : mQueue.all()) {
            ours |= a.key == s;
        }
        if (!ours) {
            return;
        }
        if (s.canceled()) {
            mQueue.remove(s);
        }
        changed();
    }

    /** The alarms changed: they are kept, and the delivery thread looks again. */
    private void changed() {
        if (mRestored.getCount() == 0) {
            mStore.save(this::records);
        }
        synchronized (mWake) {
            mWake.notifyAll();
        }
    }

    private void awaitRestored() {
        try {
            mRestored.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    @Override
    public void remove(PendingIntent operation, IAlarmListener listener) {
        int uid = Binder.getCallingUid();
        IBinder key = operation != null ? operation.getTarget().asBinder()
                : listener != null ? listener.asBinder() : null;
        if (key == null) {
            return;
        }
        awaitRestored();
        if (mQueue.removeIf(a -> a.key.equals(key)
                && (uid < Process.FIRST_APPLICATION_UID || a.uid == uid)) > 0) {
            changed();
        }
    }

    /** {@code package-reset}: the package's alarms go. */
    public java.util.Map<String, Integer> forgetPackage(String packageName) {
        // The control thread, which also tells the packages that the kept
        // alarms wait for: it does not wait for those.
        synchronized (mForgotten) {
            if (mRestored.getCount() > 0) {
                mForgotten.add(packageName);
            }
        }
        int n = mQueue.removeIf(a -> a.packageName.equals(packageName));
        changed();
        return java.util.Map.of("alarms", n);
    }

    @Override
    public void removeAll(String packageName) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, packageName);
        awaitRestored();
        mQueue.removeIf(a -> a.packageName.equals(packageName));
        changed();
    }

    @Override
    public AlarmManager.AlarmClockInfo getNextAlarmClock(int userId) {
        awaitRestored();
        AlarmQueue.Alarm<IBinder> a = mQueue.nextAlarmClock();
        return a != null ? (AlarmManager.AlarmClockInfo) a.alarmClock : null;
    }

    @Override
    public boolean canScheduleExactAlarms(String packageName) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, packageName);
        return exactAllowed(packageName, mPackages.uid(packageName));
    }

    @Override
    public boolean hasScheduleExactAlarm(String packageName, int userId) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, packageName);
        int pkgUid = mPackages.uid(packageName);
        return requests(packageName, android.Manifest.permission.SCHEDULE_EXACT_ALARM)
                && Permissions.check(android.Manifest.permission.SCHEDULE_EXACT_ALARM, pkgUid)
                == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public long getNextWakeFromIdleTime() {
        return mQueue.nextWakeupElapsed();
    }

    @Override
    public long getPrioritizedAlarmDelay() {
        // AlarmManagerService's default PRIORITY_ALARM_DELAY.
        return 9 * 60 * 1000;
    }

    // --- kept alarms (ADR 0234) ----------------------------------------------------

    /** What the file gets now: the PendingIntent alarms that can still be sent. */
    private List<AlarmStore.Record> records() {
        List<AlarmStore.Record> out = new ArrayList<>();
        for (AlarmQueue.Alarm<IBinder> a : mQueue.all()) {
            IIntentSender token = ((Payload) a.payload).operation;
            AlarmStore.Sent operation = sent(token);
            if (operation == null) {
                continue;
            }
            AlarmManager.AlarmClockInfo clock = (AlarmManager.AlarmClockInfo) a.alarmClock;
            PendingIntent show = clock != null ? clock.getShowIntent() : null;
            out.add(new AlarmStore.Record(a.packageName, a.uid, a.type, mQueue.wallTime(a),
                    a.interval, a.start.ordinal(), operation,
                    clock != null ? clock.getTriggerTime() : -1,
                    show != null ? sent(show.getTarget()) : null));
        }
        return out;
    }

    /** What {@code token} sends, or null when it is cancelled or cannot be kept. */
    private static AlarmStore.Sent sent(IIntentSender token) {
        IntentSenders.Sender s = token != null ? IntentSenders.of(token) : null;
        if (s == null || s.canceled()) {
            return null;
        }
        Parcel p = Parcel.obtain();
        try {
            p.writeTypedArray(s.intents(), 0);
            AlarmStore.Sent r = new AlarmStore.Sent(s.packageName, s.uid, s.type,
                    s.requestCode, s.flags, p.marshall());
            return AlarmStore.fits(r) ? r : null;
        } catch (RuntimeException e) {
            // Parcel.marshall refuses Binders and file descriptors.
            Slog.w(TAG, "an alarm of " + s.packageName + " is not kept when Andruna stops: "
                    + e.getMessage());
            return null;
        } finally {
            p.recycle();
        }
    }

    /** Whether the package is still the one with {@code uid}; with {@link #mForgotten} held. */
    private boolean still(String packageName, int uid) {
        return !mForgotten.contains(packageName) && mPackages.uid(packageName) == uid;
    }

    /**
     * The pending intent {@code r} of a kept alarm, as the apps get it
     * again: its creator's, whoever set the alarm. Null when that is gone.
     */
    private IntentSenders.Sender sender(AlarmStore.Sent r) {
        if (!still(r.packageName, r.uid)) {
            return null;
        }
        Parcel p = Parcel.obtain();
        try {
            p.unmarshall(r.intents, 0, r.intents.length);
            p.setDataPosition(0);
            Intent[] intents = p.createTypedArray(Intent.CREATOR);
            // What the flags asked of an existing one is done.
            int flags = r.flags & ~(PendingIntent.FLAG_NO_CREATE
                    | PendingIntent.FLAG_CANCEL_CURRENT | PendingIntent.FLAG_UPDATE_CURRENT);
            return mSenders.get(r.type, r.packageName, r.uid, r.requestCode, intents, flags);
        } catch (RuntimeException e) {
            Slog.w(TAG, "a kept alarm of " + r.packageName + " is unreadable", e);
            return null;
        } finally {
            p.recycle();
        }
    }

    /** Puts the kept alarms of packages still installed with the same uid into the queue. */
    private void restore() {
        mPackages.awaitKnown();
        List<AlarmStore.Record> kept = mStore.load();
        int n = 0;
        synchronized (mForgotten) {
            for (AlarmStore.Record r : kept) {
                if (!still(r.packageName, r.uid) || r.start < 0 || r.start >= AlarmQueue.Start.values().length) {
                    continue;
                }
                IntentSenders.Sender s = sender(r.operation);
                if (s == null) {
                    continue;
                }
                AlarmManager.AlarmClockInfo clock = null;
                if (r.clockMs >= 0) {
                    IntentSenders.Sender show = r.show != null ? sender(r.show) : null;
                    clock = new AlarmManager.AlarmClockInfo(r.clockMs,
                            show != null ? new PendingIntent((IIntentSender) show) : null);
                }
                if (mQueue.restore(s, r.packageName, r.uid, r.type, r.wallMs, r.interval,
                        AlarmQueue.Start.values()[r.start], new Payload(s, null, null), clock)
                        != null) {
                    n++;
                }
            }
            mRestored.countDown();
        }
        if (n != kept.size()) {
            // What was left out does not come back at the next start.
            changed();
        }
        if (!kept.isEmpty()) {
            Slog.i(TAG, n + " of " + kept.size() + " kept alarm(s) restored");
        }
    }

    /**
     * Tells sysd when the first alarms that start Andruna are due, on the
     * wall clock: one at its time, and one that may come later. Also when
     * there are none, once: sysd waits for this line after it started the
     * system server for an alarm.
     */
    private void tell() {
        long onTime = mQueue.firstWall(AlarmQueue.Start.ON_TIME);
        long later = mQueue.firstWall(AlarmQueue.Start.LATER);
        String line = "alarms " + (onTime < 0 ? "-" : onTime) + " " + (later < 0 ? "-" : later);
        if (!line.equals(mTold)) {
            mTold = line;
            Control.reply(line);
        }
    }

    // --- delivery ----------------------------------------------------------------

    private void run() {
        try {
            restore();
        } catch (RuntimeException e) {
            Slog.w(TAG, "the kept alarms are not restored", e);
        } finally {
            mRestored.countDown();
        }
        while (true) {
            if (mQueue.clockChanged()) {
                // The file has wall-clock times.
                changed();
            }
            List<AlarmQueue.Alarm<IBinder>> due = mQueue.takeDue();
            for (AlarmQueue.Alarm<IBinder> a : due) {
                deliver(a);
            }
            if (!due.isEmpty()) {
                // After the delivery: an end in between repeats it.
                changed();
            }
            tell();
            long delay = mQueue.delay();
            synchronized (mWake) {
                try {
                    // A wall-clock change moves RTC alarms: look again at
                    // least once a minute.
                    mWake.wait(delay < 0 ? 60_000 : Math.max(1, Math.min(delay, 60_000)));
                } catch (InterruptedException e) {
                    return;
                }
            }
        }
    }

    private void deliver(AlarmQueue.Alarm<IBinder> a) {
        Payload p = (Payload) a.payload;
        try {
            if (p.listener != null) {
                p.listener.doAlarm(new IAlarmCompleteListener.Stub() {
                    @Override
                    public void alarmComplete(IBinder who) {
                    }
                });
            } else {
                IntentSenders.Sender s = IntentSenders.of(p.operation);
                if (s == null) {
                    Slog.w(TAG, "alarm of " + a.packageName + ": not a pending intent of"
                            + " this system");
                    return;
                }
                Intent fillIn = new Intent().putExtra(Intent.EXTRA_ALARM_COUNT, a.count);
                int r = s.dispatch(0, fillIn, null, null, null);
                if (r == ActivityManager.START_CANCELED) {
                    // AlarmManagerService removes an alarm whose
                    // PendingIntent was cancelled.
                    mQueue.remove(a.key);
                }
            }
            Slog.i(TAG, "alarm of " + a.packageName + " delivered"
                    + (a.count > 1 ? " (" + a.count + " due)" : ""));
        } catch (RemoteException e) {
            Slog.w(TAG, "alarm listener of " + a.packageName + " is gone");
            mQueue.remove(a.key);
        } catch (RuntimeException e) {
            // One alarm must not end the system server, and with it be due
            // again at every start.
            Slog.e(TAG, "alarm of " + a.packageName + " not delivered", e);
            mQueue.remove(a.key);
        }
    }

}
