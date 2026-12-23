package org.andruna.server;

import android.Manifest;
import android.app.AutomaticZenRule;
import android.app.ContentProviderHolder;
import android.app.INotificationManager;
import android.app.ITransientNotification;
import android.app.ITransientNotificationCallback;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationChannelGroup;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.AttributionSource;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ParceledListSlice;
import android.os.Binder;
import android.os.Build;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.UserHandle;
import android.provider.Settings;
import android.service.notification.StatusBarNotification;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedINotificationManager;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.function.Function;

/**
 * {@code notification}: an app's notifications become Windows
 * notifications (ADR 0096). Each posted notification is written on sysd's
 * control channel ({@link NotificationCodec}); sysd publishes it to its event
 * stream and the manager shows it (ADR 0033). A click sends its content
 * intent ({@link #clicked}), a button its action's ({@link #pressed}).
 *
 * <p>Implemented: enqueueNotificationWithTag, cancelNotificationWithTag,
 * cancelAllNotifications, getAppActiveNotifications, getActiveNotifications
 * (system callers: Android requires ACCESS_NOTIFICATIONS), the channel and
 * channel group calls of an app's own package, setNotificationDelegate,
 * getNotificationDelegate and canNotifyAsPackage (the delegate posts and
 * cancels for the package), areNotificationsEnabledForPackage
 * and getPackageImportance (the POST_NOTIFICATIONS grant: Android's per-app
 * switch is that permission), getZenMode (off: Andruna has no do-not-disturb
 * of its own), enqueueTextToast, enqueueToast, cancelToast and finishToken
 * ({@link AppToasts}).
 *
 * <p>Answered as a device without the feature, or where the user allowed
 * this app nothing of it: bubbles, promoted notifications, notification
 * listeners and assistants, and do-not-disturb access
 * (its setters throw Android's SecurityException). Other methods: Android's
 * unsupported path.
 *
 * <p>Channels, groups and delegates are kept across system server starts,
 * with the identity of the notifications Windows still shows, so that an
 * app can cancel one from before ({@link NotificationStore}). As after a
 * restart of a device, those are not the app's active notifications any
 * more, and ongoing ones are taken away: what they told of ended.
 */
public final class NotificationManagerService extends UnsupportedINotificationManager
        implements Control.ClickListener {
    public static final String NAME = "notification";
    private static final String TAG = "AndrunaNotifications";

    private final Control mControl;
    private final Packages mPackages;
    private final IntentSenders mIntentSenders;
    private final Coverage mCoverage;


    private final Map<String, NotificationState.App> mApps = new HashMap<>();
    private NotificationStore mStore = new NotificationStore(null);

    /**
     * Writes the lines to sysd in the order of the calls, off the Binder
     * threads (an image may be read from an app), and runs what is due
     * later.
     */
    private final ScheduledExecutorService mWork = thread("AndrunaNotifications");
    private final ToastQueue mToasts =
            new ToastQueue((ms, task) -> mWork.schedule(task, ms, TimeUnit.MILLISECONDS));
    private NotificationImages mImages = new NotificationImages(authority -> null);

    public NotificationManagerService(Control control, Packages packages,
            IntentSenders intentSenders) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mPackages = packages;
        mIntentSenders = intentSenders;
        mCoverage = new Coverage(NAME, getClass(), INotificationManager.Stub.class);
        control.setNotificationsOffListener(pkg -> mWork.execute(() -> turnedOff(pkg)));
    }

    /**
     * The user turned {@code pkg}'s notifications off: those shown go, the
     * ongoing ones too, as on Android.
     */
    private synchronized void turnedOff(String pkg) {
        NotificationState.App app = mApps.get(pkg);
        // Turned on again meanwhile, or none.
        if (app != null && !granted(mPackages.uid(pkg))) {
            remove(pkg, app.cancelAll(null));
            changed();
        }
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

    /**
     * Takes up what {@code store} kept and keeps it there from now on;
     * {@code providers} gives the published provider of an authority.
     */
    synchronized void start(NotificationStore store,
            Function<String, ContentProviderHolder> providers) {
        mImages = new NotificationImages(providers);
        mStore = store;
        mApps.putAll(NotificationState.load(store));
        mApps.forEach((pkg, app) -> {
            for (NotificationStore.Shown s : new ArrayList<>(app.earlier.values())) {
                if (s.ongoing) {
                    app.cancel(s.tag, s.id);
                    remove(pkg, s.tag, s.id);
                    changed();
                }
            }
        });
        // A pending intent of theirs that was sent once, cancelled or changed
        // is not kept as it was. On the work thread: it takes the lock.
        mIntentSenders.addChangeListener(s -> mWork.execute(() -> senderChanged(s)));
        Thread t = new Thread(this::restoreIntents, "andruna-notification-intents");
        t.setDaemon(true);
        t.start();
    }

    /** What the notifications from before send can be sent (or never will be). */
    private final java.util.concurrent.CountDownLatch mRestored =
            new java.util.concurrent.CountDownLatch(1);

    /**
     * Makes the pending intents of the notifications Windows shows from
     * before again, as the apps get them: of the packages still installed
     * with the uid they had.
     */
    private void restoreIntents() {
        try {
            mPackages.awaitKnown();
            synchronized (this) {
                // Turned off while no system server ran.
                for (String pkg : new ArrayList<>(mApps.keySet())) {
                    if (mPackages.uid(pkg) > 0) {
                        turnedOff(pkg);
                    }
                }
                for (NotificationState.App app : mApps.values()) {
                    for (NotificationStore.Shown s : app.earlier.values()) {
                        restore(s.content);
                        s.presses.forEach(p -> restore(p.intent));
                    }
                }
            }
        } catch (RuntimeException e) {
            Slog.w(TAG, "what notifications from before send is not restored", e);
        } finally {
            mRestored.countDown();
        }
    }

    private synchronized void senderChanged(IntentSenders.Sender s) {
        for (NotificationState.App app : mApps.values()) {
            if (app.sends(s)) {
                changed();
                return;
            }
        }
    }

    /** Packages reset before {@link #mRestored}: their intents stay gone. */
    private final java.util.Set<String> mForgotten = new java.util.HashSet<>();

    private void restore(KeptIntent k) {
        if (k != null && !mForgotten.contains(k.packageName)
                && mPackages.uid(k.packageName) == k.uid) {
            k.sender = mIntentSenders.restore(k);
        }
    }

    /** The notification from before with {@code tag} and {@code id}, or null. */
    private NotificationStore.Shown earlier(String pkg, String tag, int id) {
        try {
            mRestored.await(30, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        synchronized (this) {
            return app(pkg).earlier.get(key(tag, id));
        }
    }

    private int send(String pkg, KeptIntent k, Intent fillIn) {
        return k != null && k.sender != null
                ? send(pkg, mPackages.uid(pkg), (IntentSenders.Sender) k.sender, fillIn)
                : android.app.ActivityManager.START_CANCELED;
    }

    /** The kept state changed: it is written soon. */
    private void changed() {
        mStore.save(this::kept);
    }

    private synchronized Map<String, NotificationStore.App> kept() {
        return NotificationState.keep(mApps);
    }

    private static ScheduledExecutorService thread(String name) {
        return Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, name);
            t.setDaemon(true);
            return t;
        });
    }

    /** Windows shows the notification no more. */
    private void remove(String pkg, String tag, int id) {
        mWork.execute(() -> Control.reply(
                NotificationCodec.unnotifyLine(pkg, id, tag != null ? tag : "")));
    }

    private void remove(String pkg, List<NotificationStore.Shown> shown) {
        for (NotificationStore.Shown s : shown) {
            remove(pkg, s.tag, s.id);
        }
    }

    private synchronized NotificationState.App app(String pkg) {
        return mApps.computeIfAbsent(pkg, k -> new NotificationState.App());
    }

    private static String key(String tag, int id) {
        return NotificationState.key(tag, id);
    }

    /**
     * The uid of {@code pkg} for a caller that runs as it, or as {@code as},
     * the package it lets post for it (setNotificationDelegate). Throws for
     * another caller.
     */
    private int uidFor(String pkg, String as) {
        int caller = Binder.getCallingUid();
        if (as != null && !as.equals(pkg) && caller >= Process.FIRST_APPLICATION_UID
                && isDelegate(pkg, as)) {
            Callers.checkPackage(mControl, caller, as);
            return mPackages.uid(pkg);
        }
        Callers.checkPackage(mControl, caller, pkg);
        return caller;
    }

    private synchronized boolean isDelegate(String pkg, String as) {
        NotificationState.App app = mApps.get(pkg);
        return app != null && as.equals(app.delegate);
    }

    private int targetSdk(String pkg) {
        try {
            ApplicationInfo ai = mPackages.applicationInfo(pkg, 0);
            return ai != null ? ai.targetSdkVersion : Build.VERSION.SDK_INT;
        } catch (RuntimeException e) {
            return Build.VERSION.SDK_INT;
        }
    }

    private static boolean granted(int uid) {
        return Permissions.check(Manifest.permission.POST_NOTIFICATIONS, uid)
                == PackageManager.PERMISSION_GRANTED;
    }

    /** Opens an app whose notification does not say what to start. */
    interface Apps {
        /** The user clicked a notification of the app {@code uid}. */
        void touched(int uid);

        void open(String packageName);

        /** Whether the user works in the app {@code packageName} now. */
        boolean inFront(String packageName);

        /** Runs {@code r}, which starts activities, in order with other starts. */
        void later(Runnable r);
    }

    private volatile Apps mOpener;

    void setApps(Apps apps) {
        mOpener = apps;
    }

    /**
     * The user clicked the notification {@code id} with {@code tag}: its
     * content intent is sent for the user, and with
     * {@code FLAG_AUTO_CANCEL} it goes. One without a content intent opens
     * its app.
     */
    /** Clicks on the notifications sysd shows for apps' downloads (ADR 0220). */
    private volatile java.util.function.BiConsumer<String, Integer> mDownloadClicks;

    void setDownloadClicks(java.util.function.BiConsumer<String, Integer> clicks) {
        mDownloadClicks = clicks;
    }

    @Override
    public void clicked(String pkg, int id, String tag) {
        java.util.function.BiConsumer<String, Integer> downloads = mDownloadClicks;
        if (DownloadsProvider.NOTIFICATION_TAG.equals(tag) && downloads != null) {
            downloads.accept(pkg, id);
            return;
        }
        NotificationStore.Shown before = earlier(pkg, tag, id);
        StatusBarNotification sbn;
        synchronized (this) {
            NotificationState.App app = app(pkg);
            // Again, now with the lock held until it goes: of two clicks at
            // once only one finds it.
            before = app.earlier.get(key(tag, id));
            sbn = app.active.get(NotificationState.key(tag, id));
            boolean goes = sbn != null
                    ? (sbn.getNotification().flags & Notification.FLAG_AUTO_CANCEL) != 0
                    : before != null && before.autoCancel;
            if (goes && app.cancel(tag, id)) {
                remove(pkg, tag, id);
                changed();
            }
        }
        if (sbn == null && before != null) {
            int r = send(pkg, before.content, null);
            Slog.i(TAG, pkg + ": click on notification " + id + " from before: " + r);
            if (r < 0) {
                mOpener.open(pkg);
            }
            return;
        }
        PendingIntent pi = sbn != null ? sbn.getNotification().contentIntent : null;
        int r = pi != null ? send(sbn, pi, null) : android.app.ActivityManager.START_CANCELED;
        Slog.i(TAG, pkg + ": click on notification " + id + (pi != null ? ": sent (" + r + ")"
                : sbn != null ? " without an intent" : ", which is not known"));
        if (r < 0) {
            mOpener.open(pkg);
        }
    }

    /**
     * The user pressed the button of the action {@code index}: its intent
     * is sent for the user, with {@code text} as its input's result. The
     * notification stays until the app changes it, as on Android. When it is
     * not known any more, or the app changed the action since it was shown,
     * the app is opened: it can show what became of it.
     */
    @Override
    public void pressed(String pkg, int id, String tag, int index, int key, String text,
            boolean locked) {
        NotificationStore.Shown before = earlier(pkg, tag, id);
        StatusBarNotification sbn;
        synchronized (this) {
            sbn = app(pkg).active.get(NotificationState.key(tag, id));
        }
        if (sbn == null && before != null) {
            pressedBefore(pkg, before, index, key, text, locked);
            return;
        }
        Notification.Action a = sbn != null
                ? NotificationActions.find(sbn.getNotification(), index, key) : null;
        String what = pkg + ": action " + index + " of notification " + id;
        if (a == null) {
            Slog.i(TAG, what + (sbn == null ? ", which is not known" : " changed") + ": opened");
            mOpener.open(pkg);
            return;
        }
        if (locked && a.isAuthenticationRequired()) {
            Slog.i(TAG, what + " needs an unlocked session: not sent");
            return;
        }
        if (text == null && NotificationActions.textInput(a) != null) {
            Slog.i(TAG, what + " without its text: not sent");
            return;
        }
        Slog.i(TAG, what + ": sent ("
                + send(sbn, a.actionIntent, NotificationActions.fillIn(a, text)) + ")");
    }

    /** {@link #pressed} for a notification from before this system server. */
    private void pressedBefore(String pkg, NotificationStore.Shown n, int index, int key,
            String text, boolean locked) {
        String what = pkg + ": action " + index + " of notification " + n.id + " from before";
        for (NotificationStore.Press p : n.presses) {
            if (p.index != index || p.key != key) {
                continue;
            }
            if (locked && p.unlocked) {
                Slog.i(TAG, what + " needs an unlocked session: not sent");
                return;
            }
            if (text == null && p.input != null) {
                Slog.i(TAG, what + " without its text: not sent");
                return;
            }
            int r = send(pkg, p.intent, NotificationActions.fillIn(p, text));
            Slog.i(TAG, what + ": " + r);
            if (r < 0) {
                mOpener.open(pkg);
            }
            return;
        }
        Slog.i(TAG, what + " is not known: opened");
        mOpener.open(pkg);
    }

    /**
     * Sends an intent of {@code sbn} for the user. A receiver or service it
     * names may start activities then only if the app targets less than
     * Android 12: for later ones Android blocks a start the user did not ask
     * for directly (a "notification trampoline"), unless the app is visible.
     */
    private int send(StatusBarNotification sbn, PendingIntent pi, android.content.Intent fillIn) {
        IntentSenders.Sender s = IntentSenders.of(pi.getTarget());
        return s == null ? android.app.ActivityManager.START_CANCELED
                : send(sbn.getPackageName(), sbn.getUid(), s, fillIn);
    }

    /** How long a press waits for the disk. */
    private static final long SPENT_MS = 3_000;

    private int send(String pkg, int uid, IntentSenders.Sender s, Intent fillIn) {
        if (s.type == android.app.ActivityManager.INTENT_SENDER_ACTIVITY
                || targetSdk(pkg) < Build.VERSION_CODES.S) {
            mOpener.touched(uid);
        }
        IntentSenders.Caller user = new IntentSenders.Caller(android.os.Process.SYSTEM_UID);
        user.user = true;
        if (s.spend()) {
            // First on the disk: a system server that ends now does not send
            // it again at the next press.
            changed();
            if (!StateWriter.SYSTEM.flush(SPENT_MS)) {
                Slog.w(TAG, pkg + ": a one-shot intent is sent before that is kept");
            }
        }
        return s.dispatch(0, fillIn, null, null, null, user);
    }

    // --- posting -----------------------------------------------------------------

    @Override
    public void enqueueNotificationWithTag(String pkg, String opPkg, String tag, int id,
            Notification notification, int userId) {
        int uid = uidFor(pkg, opPkg);
        if (notification == null) {
            throw new IllegalArgumentException("null notification");
        }
        // Android drops a notification of an app without POST_NOTIFICATIONS
        // (the user turned its notifications off, or never allowed them), but
        // not the controls of what it plays. (Those of a call in progress
        // neither, which needs the telecom service.)
        if (!granted(uid) && !notification.isMediaNotification()) {
            Slog.i(TAG, pkg + ": notification " + id + " not shown: POST_NOTIFICATIONS is not granted");
            return;
        }
        int importance;
        String channelId = notification.getChannelId();
        NotificationState.App app = app(pkg);
        synchronized (this) {
            NotificationChannel ch = app.channel(channelId);
            if (ch == null && targetSdk(pkg) >= Build.VERSION_CODES.O) {
                // As Android: no channel, no notification (it logs and shows a
                // developer warning).
                Slog.w(TAG, pkg + ": no channel \"" + channelId + "\" for notification " + id
                        + "; not shown");
                return;
            }
            importance = ch != null ? ch.getImportance() : NotificationManager.IMPORTANCE_DEFAULT;
            if (importance == NotificationManager.IMPORTANCE_UNSPECIFIED) {
                importance = NotificationManager.IMPORTANCE_DEFAULT;
            }
        }
        if (importance == NotificationManager.IMPORTANCE_NONE) {
            Slog.i(TAG, pkg + ": channel " + channelId + " is blocked; notification " + id
                    + " not shown");
            return;
        }
        long now = System.currentTimeMillis();
        StatusBarNotification sbn = new StatusBarNotification(pkg, opPkg != null ? opPkg : pkg, id,
                tag, uid, Binder.getCallingPid(), notification, UserHandle.of(userId), null, now);
        if (notification.fullScreenIntent != null && !mayFullScreen(pkg)) {
            // As Android tells the app that asks for its active notifications.
            notification.fullScreenIntent = null;
            notification.flags |= Notification.FLAG_FSI_REQUESTED_BUT_DENIED;
            Slog.i(TAG, pkg + ": notification " + id + " without its full-screen intent: the user"
                    + " has not allowed it");
        }
        String activity = activityOf(pkg, notification.contentIntent);
        int shownAs = importance;
        boolean first;
        synchronized (this) {
            // Turned off since the check above: turnedOff was here or comes.
            if (!granted(uid) && !notification.isMediaNotification()) {
                return;
            }
            first = !app.active.containsKey(NotificationState.key(tag, id));
            app.posted(sbn);
            changed();
            // With the lock held: the lines have the order of the state.
            mWork.execute(() -> {
                try {
                    Control.reply(NotificationLine.of(sbn, shownAs, activity, mImages));
                } catch (RuntimeException e) {
                    Slog.e(TAG, pkg + ": notification " + id + " not shown", e);
                }
            });
        }
        if (first) {
            openFullScreen(sbn, importance);
        }
    }

    /**
     * The activity the content intent starts, when it is one of the app's own
     * activities named by component; null otherwise (the click opens the
     * launcher activity).
     */
    private String activityOf(String pkg, PendingIntent pi) {
        if (pi == null) {
            return null;
        }
        IntentSenders.Sender s = IntentSenders.of(pi.getTarget());
        if (s == null || s.canceled() || s.type != android.app.ActivityManager.INTENT_SENDER_ACTIVITY
                || !s.packageName.equals(pkg)) {
            return null;
        }
        Intent i = s.intent();
        ComponentName c = i != null ? i.getComponent() : null;
        if (c == null || !c.getPackageName().equals(pkg)) {
            return null;
        }
        return c.getClassName();
    }

    @Override
    public void cancelNotificationWithTag(String pkg, String opPkg, String tag, int id,
            int userId) {
        uidFor(pkg, opPkg);
        synchronized (this) {
            if (app(pkg).cancel(tag, id)) {
                remove(pkg, tag, id);
                changed();
            }
        }
    }

    /**
     * {@code package-reset}: the package's notifications are removed from
     * Windows, its channels and groups forgotten (Android's
     * NotificationManagerService.clearData).
     */
    public Map<String, Integer> forgetPackage(String pkg) {
        mToasts.forget(pkg);
        int channels;
        List<NotificationStore.Shown> shown;
        synchronized (this) {
            if (mRestored.getCount() > 0) {
                mForgotten.add(pkg);
            }
            NotificationState.App app = mApps.remove(pkg);
            if (app == null) {
                return Map.of();
            }
            channels = app.channels().size();
            shown = app.cancelAll(null);
            remove(pkg, shown);
        }
        changed();
        return Map.of("notifications", shown.size(), "channels", channels);
    }

    /** {@code pkg} was uninstalled: another one of that name is no app's delegate. */
    public Map<String, Integer> packageRemoved(String pkg) {
        synchronized (this) {
            for (NotificationState.App app : mApps.values()) {
                if (pkg.equals(app.delegate)) {
                    app.delegate = null;
                }
            }
        }
        changed();
        return Map.of();
    }

    @Override
    public void cancelAllNotifications(String pkg, int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            remove(pkg, app(pkg).cancelAll(null));
            changed();
        }
    }

    @Override
    public ParceledListSlice getAppActiveNotifications(String callingPkg, int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), callingPkg);
        synchronized (this) {
            return new ParceledListSlice<>(new ArrayList<>(app(callingPkg).active.values()));
        }
    }

    @Override
    public StatusBarNotification[] getActiveNotifications(String callingPkg) {
        if (Permissions.check(Manifest.permission.ACCESS_NOTIFICATIONS, Binder.getCallingUid())
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("getActiveNotifications needs ACCESS_NOTIFICATIONS");
        }
        List<StatusBarNotification> all = new ArrayList<>();
        synchronized (this) {
            for (NotificationState.App a : mApps.values()) {
                all.addAll(a.active.values());
            }
        }
        return all.toArray(new StatusBarNotification[0]);
    }

    // --- toasts -----------------------------------------------------------------------

    @Override
    public boolean enqueueTextToast(String pkg, IBinder token, CharSequence text, int duration,
            boolean isUiContext, int displayId, ITransientNotificationCallback callback) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        if (text == null || text.length() == 0) {
            return false;
        }
        return mToasts.enqueue(AppToasts.text(pkg, token, text.toString(), duration, callback));
    }

    @Override
    public boolean enqueueToast(String pkg, IBinder token, ITransientNotification callback,
            int duration, boolean isUiContext, int displayId) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, pkg);
        if (callback == null) {
            return false;
        }
        if (TaskWindows.INSTANCE.of(Binder.getCallingPid()) == null) {
            // The toast is a window in the app's task window. Android does
            // not show one of an app in the background either, when it
            // targets Android 11 or later.
            if (targetSdk(pkg) < Build.VERSION_CODES.R) {
                Missing.count(uid, NAME + ".enqueueToast.background");
            }
            Slog.w(TAG, pkg + ": custom-view toast of an app without a window not shown");
            return false;
        }
        return mToasts.enqueue(AppToasts.window(pkg, token, callback, duration));
    }

    @Override
    public void cancelToast(String pkg, IBinder token) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        if (token != null) {
            mToasts.cancel(pkg, token);
        }
    }

    @Override
    public void finishToken(String pkg, IBinder token) {
        // The app removed its toast's window; the token of the window has
        // nothing more behind it here.
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
    }

    // --- whether an app may post ---------------------------------------------------

    @Override
    public boolean areNotificationsEnabledForPackage(String pkg, int uid) {
        int caller = Binder.getCallingUid();
        if (caller != uid) {
            Callers.checkPackage(mControl, caller, "android");
        }
        return granted(uid);
    }

    @Override
    public int getPackageImportance(String pkg) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, pkg);
        return granted(uid) ? NotificationManager.IMPORTANCE_DEFAULT
                : NotificationManager.IMPORTANCE_NONE;
    }

    @Override
    public int getZenMode() {
        // Andruna has no do-not-disturb of its own; Windows' focus settings
        // apply to the notifications it shows.
        return Settings.Global.ZEN_MODE_OFF;
    }

    @Override
    public boolean areBubblesAllowed(String pkg) {
        return false;
    }

    @Override
    public int getBubblePreferenceForPackage(String pkg, int uid) {
        return NotificationManager.BUBBLE_PREFERENCE_NONE;
    }

    @Override
    public boolean areBubblesEnabled(UserHandle user) {
        return false;
    }

    @Override
    public boolean canUseFullScreenIntent(AttributionSource source) {
        source.enforceCallingUid();
        String pkg = source.getPackageName();
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        return mayFullScreen(pkg);
    }

    /**
     * Whether notifications of {@code pkg} may open their full-screen
     * activity: an app for alarms or calls may until the user says
     * otherwise, every other app once the user allowed it (ADR 0237).
     */
    private boolean mayFullScreen(String pkg) {
        Control.Pkg p = mControl.pkg(pkg);
        return p != null && p.ops.contains(PermissionRequests.FULL_SCREEN.op);
    }

    /**
     * Opens the full-screen activity of the new notification {@code sbn},
     * for an alarm or a call. As on Android not for an update of one shown
     * already, nor for one that is not of high importance; and not while the
     * user works in the app, which shows it there.
     */
    private void openFullScreen(StatusBarNotification sbn, int importance) {
        PendingIntent pi = sbn.getNotification().fullScreenIntent;
        String pkg = sbn.getPackageName();
        Apps apps = mOpener;
        if (pi == null || importance < NotificationManager.IMPORTANCE_HIGH || apps == null) {
            return;
        }
        String what = pkg + ": full-screen intent of notification " + sbn.getId();
        if (apps.inFront(pkg)) {
            Slog.i(TAG, what + " not sent: the app is in front");
            return;
        }
        apps.later(() -> Slog.i(TAG, what + ": sent (" + send(sbn, pi, null) + ")"));
    }

    /** Promoted ("live update") notifications have no place in Windows. */
    @Override
    public boolean canBePromoted(String pkg) {
        return false;
    }

    /** Apps are not suspended, so their notifications are never held back. */
    @Override
    public boolean isPackagePaused(String pkg) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        return false;
    }

    @Override
    public boolean shouldHideSilentStatusIcons(String callingPkg) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), callingPkg);
        return false;
    }

    // --- listeners and assistants: none is allowed -----------------------------------

    @Override
    public boolean isNotificationListenerAccessGranted(ComponentName listener) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), listener.getPackageName());
        return false;
    }

    @Override
    public boolean isNotificationAssistantAccessGranted(ComponentName assistant) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), assistant.getPackageName());
        return false;
    }

    /** As Android for a listener the user did not allow: it is not bound. */
    @Override
    public void requestBindListener(ComponentName listener) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), listener.getPackageName());
    }

    @Override
    public void requestUnbindListenerComponent(ComponentName listener) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), listener.getPackageName());
    }

    // --- do not disturb: off, and no app may change it -------------------------------

    @Override
    public boolean isNotificationPolicyAccessGranted(String pkg) {
        return false;
    }

    /** Nothing is held back. */
    @Override
    public NotificationManager.Policy getNotificationPolicy(String pkg) {
        return new NotificationManager.Policy(NotificationManager.Policy.PRIORITY_CATEGORY_ALARMS
                | NotificationManager.Policy.PRIORITY_CATEGORY_CALLS
                | NotificationManager.Policy.PRIORITY_CATEGORY_CONVERSATIONS
                | NotificationManager.Policy.PRIORITY_CATEGORY_EVENTS
                | NotificationManager.Policy.PRIORITY_CATEGORY_MEDIA
                | NotificationManager.Policy.PRIORITY_CATEGORY_MESSAGES
                | NotificationManager.Policy.PRIORITY_CATEGORY_REMINDERS
                | NotificationManager.Policy.PRIORITY_CATEGORY_REPEAT_CALLERS
                | NotificationManager.Policy.PRIORITY_CATEGORY_SYSTEM,
                NotificationManager.Policy.PRIORITY_SENDERS_ANY,
                NotificationManager.Policy.PRIORITY_SENDERS_ANY);
    }

    @Override
    public NotificationManager.Policy getConsolidatedNotificationPolicy() {
        return getNotificationPolicy(null);
    }

    @Override
    public boolean areChannelsBypassingDnd() {
        return false;
    }

    private static SecurityException noPolicyAccess() {
        return new SecurityException("Notification policy access denied");
    }

    @Override
    public void setNotificationPolicy(String pkg, NotificationManager.Policy policy,
            boolean fromUser) {
        throw noPolicyAccess();
    }

    @Override
    public void setInterruptionFilter(String pkg, int filter, boolean fromUser) {
        throw noPolicyAccess();
    }

    @Override
    public AutomaticZenRule getAutomaticZenRule(String id) {
        throw noPolicyAccess();
    }

    @Override
    public ParceledListSlice getAutomaticZenRules() {
        throw noPolicyAccess();
    }

    @Override
    public String addAutomaticZenRule(AutomaticZenRule rule, String pkg, boolean fromUser) {
        throw noPolicyAccess();
    }

    @Override
    public boolean updateAutomaticZenRule(String id, AutomaticZenRule rule, boolean fromUser) {
        throw noPolicyAccess();
    }

    @Override
    public boolean removeAutomaticZenRule(String id, boolean fromUser) {
        throw noPolicyAccess();
    }

    // --- delegates -----------------------------------------------------------------

    /**
     * {@code delegate} may post, update and cancel notifications of the
     * calling package from now on (Firebase lets Google Play services do
     * it); null takes it back. As on Android, one that is not installed
     * changes nothing.
     */
    @Override
    public void setNotificationDelegate(String callingPkg, String delegate) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), callingPkg);
        if (delegate != null && mPackages.applicationInfo(delegate, 0) == null) {
            Slog.i(TAG, callingPkg + ": delegate " + delegate + " is not installed");
            return;
        }
        synchronized (this) {
            app(callingPkg).delegate = delegate;
            changed();
        }
    }

    @Override
    public synchronized String getNotificationDelegate(String callingPkg) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), callingPkg);
        return app(callingPkg).delegate;
    }

    @Override
    public boolean canNotifyAsPackage(String callingPkg, String targetPkg, int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), callingPkg);
        return callingPkg.equals(targetPkg) || isDelegate(targetPkg, callingPkg);
    }

    // --- channels ------------------------------------------------------------------

    @Override
    public void createNotificationChannels(String pkg, ParceledListSlice channelsList) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        @SuppressWarnings("unchecked")
        List<NotificationChannel> list = channelsList != null ? channelsList.getList() : List.of();
        synchronized (this) {
            NotificationState.App app = app(pkg);
            for (NotificationChannel ch : list) {
                NotificationState.createChannel(app, ch);
            }
            changed();
        }
    }

    @Override
    public NotificationChannel getNotificationChannel(String callingPkg, int userId, String pkg,
            String channelId) {
        uidFor(pkg, callingPkg);
        synchronized (this) {
            return app(pkg).channel(channelId);
        }
    }

    @Override
    public NotificationChannel getConversationNotificationChannel(String callingPkg, int userId,
            String pkg, String channelId, boolean returnParentIfNoConversationChannel,
            String conversationId) {
        uidFor(pkg, callingPkg);
        synchronized (this) {
            NotificationState.App app = app(pkg);
            for (NotificationChannel ch : app.channels()) {
                if (conversationId != null && conversationId.equals(ch.getConversationId())
                        && channelId != null && channelId.equals(ch.getParentChannelId())) {
                    return ch;
                }
            }
            return returnParentIfNoConversationChannel ? app.channel(channelId) : null;
        }
    }

    @Override
    public ParceledListSlice getNotificationChannels(String callingPkg, String targetPkg,
            int userId) {
        uidFor(targetPkg, callingPkg);
        synchronized (this) {
            return new ParceledListSlice<>(app(targetPkg).channels());
        }
    }

    @Override
    public void deleteNotificationChannel(String pkg, String channelId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        if (NotificationChannel.DEFAULT_CHANNEL_ID.equals(channelId)) {
            throw new IllegalArgumentException("Cannot delete default channel");
        }
        synchronized (this) {
            NotificationState.App app = app(pkg);
            NotificationChannel ch = app.channel(channelId);
            if (ch == null) {
                return;
            }
            ch.setDeleted(true);
            ch.setDeletedTimeMs(System.currentTimeMillis());
            // Android cancels the channel's notifications with it.
            remove(pkg, app.cancelAll(channelId));
            changed();
        }
    }

    @Override
    public void createNotificationChannelGroups(String pkg, ParceledListSlice channelGroupList) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        @SuppressWarnings("unchecked")
        List<NotificationChannelGroup> list =
                channelGroupList != null ? channelGroupList.getList() : List.of();
        synchronized (this) {
            NotificationState.App app = app(pkg);
            for (NotificationChannelGroup g : list) {
                if (g == null || g.getId() == null) {
                    throw new IllegalArgumentException("channel group without an id");
                }
                app.groups.put(g.getId(), g);
            }
            changed();
        }
    }

    @Override
    public NotificationChannelGroup getNotificationChannelGroup(String pkg, String groupId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            NotificationState.App app = app(pkg);
            return app.withChannels(app.groups.get(groupId));
        }
    }

    @Override
    public ParceledListSlice getNotificationChannelGroups(String pkg) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            NotificationState.App app = app(pkg);
            List<NotificationChannelGroup> out = new ArrayList<>();
            for (NotificationChannelGroup g : app.groups.values()) {
                out.add(app.withChannels(g));
            }
            return new ParceledListSlice<>(out);
        }
    }

    @Override
    public ParceledListSlice getNotificationChannelGroupsWithoutChannels(String pkg) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            return new ParceledListSlice<>(new ArrayList<>(app(pkg).groups.values()));
        }
    }

    @Override
    public void deleteNotificationChannelGroup(String pkg, String groupId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        List<String> channels = new ArrayList<>();
        synchronized (this) {
            NotificationState.App app = app(pkg);
            app.groups.remove(groupId);
            changed();
            for (NotificationChannel ch : app.channels()) {
                if (groupId != null && groupId.equals(ch.getGroup())) {
                    channels.add(ch.getId());
                }
            }
        }
        for (String id : channels) {
            deleteNotificationChannel(pkg, id);
        }
    }
}
