package org.andruna.server;

import android.Manifest;
import android.app.INotificationManager;
import android.app.ITransientNotification;
import android.app.ITransientNotificationCallback;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationChannelGroup;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ParceledListSlice;
import android.graphics.Bitmap;
import android.graphics.drawable.Icon;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.UserHandle;
import android.provider.Settings;
import android.service.notification.StatusBarNotification;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedINotificationManager;

import java.io.ByteArrayOutputStream;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Timer;
import java.util.TimerTask;

/**
 * {@code notification}: an app's notifications become Windows
 * notifications (ADR 0096). Each posted notification is written on sysd's
 * control channel ({@link NotificationCodec}); sysd publishes it to its event
 * stream and the manager shows it (ADR 0033). A click sends its content
 * intent ({@link #clicked}).
 *
 * <p>Implemented: enqueueNotificationWithTag, cancelNotificationWithTag,
 * cancelAllNotifications, getAppActiveNotifications, getActiveNotifications
 * (system callers: Android requires ACCESS_NOTIFICATIONS), the channel and
 * channel group calls of an app's own package, areNotificationsEnabledForPackage
 * and getPackageImportance (the POST_NOTIFICATIONS grant: Android's per-app
 * switch is that permission), getZenMode (off: Andruna has no do-not-disturb
 * of its own), areBubblesAllowed and getBubblePreferenceForPackage (no
 * bubbles), isNotificationPolicyAccessGranted (no), getNotificationDelegate
 * (none), canNotifyAsPackage (no), enqueueTextToast (sysd shows Android's
 * toast bubble over the app's window, ADR 0096), enqueueToast (false: a
 * custom-view toast is a window the app adds, which is not mapped yet),
 * cancelToast (the toast goes after its duration). Other methods: Android's
 * unsupported path.
 *
 * <p>Channels and active notifications live while the system server runs;
 * they are not persisted yet, so an app creates its channels again on its
 * next start, as apps do at every start.
 */
public final class NotificationManagerService extends UnsupportedINotificationManager {
    public static final String NAME = "notification";
    private static final String TAG = "AndrunaNotifications";

    private final Control mControl;
    private final Packages mPackages;
    private final IntentSenders mIntentSenders;
    private final Coverage mCoverage;

    /** Per package. */
    private static final class AppState {
        final Map<String, NotificationChannel> channels = new LinkedHashMap<>();
        final Map<String, NotificationChannelGroup> groups = new LinkedHashMap<>();
        /** Active notifications by "tag\0id". */
        final Map<String, StatusBarNotification> active = new LinkedHashMap<>();
    }

    private final Map<String, AppState> mApps = new HashMap<>();
    /** Tells apps when their text toasts are hidden. */
    private final Timer mToastTimer = new Timer("AndrunaToasts", true);

    /** Toast.LENGTH_SHORT and LENGTH_LONG, as NotificationManagerService shows them. */
    static final int SHORT_DELAY_MS = 2000;
    static final int LONG_DELAY_MS = 3500;

    public NotificationManagerService(Control control, Packages packages,
            IntentSenders intentSenders) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mPackages = packages;
        mIntentSenders = intentSenders;
        mCoverage = new Coverage(NAME, getClass(), INotificationManager.Stub.class);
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

    private synchronized AppState app(String pkg) {
        return mApps.computeIfAbsent(pkg, k -> new AppState());
    }

    private static String key(String tag, int id) {
        return (tag == null ? "" : tag) + '\0' + id;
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
    }

    private volatile Apps mOpener;

    void setApps(Apps apps) {
        mOpener = apps;
    }

    /**
     * The user clicked the notification {@code id} with {@code tag}: its
     * content intent is sent for the user, and with
     * {@code FLAG_AUTO_CANCEL} it goes. One without a content intent, or
     * posted before this system server started, opens its app.
     */
    void clicked(String pkg, int id, String tag) {
        StatusBarNotification sbn;
        boolean cancel;
        synchronized (this) {
            AppState app = app(pkg);
            sbn = app.active.get(key(tag, id));
            cancel = sbn != null && (sbn.getNotification().flags
                    & Notification.FLAG_AUTO_CANCEL) != 0;
            if (cancel) {
                app.active.remove(key(tag, id));
            }
        }
        if (cancel) {
            Control.reply(NotificationCodec.unnotifyLine(pkg, id, tag != null ? tag : ""));
        }
        Apps apps = mOpener;
        PendingIntent pi = sbn != null ? sbn.getNotification().contentIntent : null;
        IntentSenders.Sender s = pi != null ? IntentSenders.of(pi.getTarget()) : null;
        int r = android.app.ActivityManager.START_CANCELED;
        if (s != null) {
            apps.touched(sbn.getUid());
            IntentSenders.Caller user = new IntentSenders.Caller(android.os.Process.SYSTEM_UID);
            user.user = true;
            r = s.dispatch(0, null, null, null, null, user);
        }
        Slog.i(TAG, pkg + ": click on notification " + id + (s != null ? ": sent (" + r + ")"
                : sbn != null ? " without an intent" : ", which is not known"));
        if (r < 0) {
            apps.open(pkg);
        }
    }

    // --- posting -----------------------------------------------------------------

    @Override
    public void enqueueNotificationWithTag(String pkg, String opPkg, String tag, int id,
            Notification notification, int userId) {
        int uid = Binder.getCallingUid();
        Callers.checkPackage(mControl, uid, pkg);
        if (notification == null) {
            throw new IllegalArgumentException("null notification");
        }
        // Android drops a notification of an app without POST_NOTIFICATIONS
        // (the user turned its notifications off, or never allowed them).
        if (!granted(uid)) {
            Slog.i(TAG, pkg + ": notification " + id + " not shown: POST_NOTIFICATIONS is not granted");
            return;
        }
        int importance;
        String channelId = notification.getChannelId();
        AppState app = app(pkg);
        synchronized (this) {
            NotificationChannel ch = channelId != null ? app.channels.get(channelId) : null;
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
        synchronized (this) {
            app.active.put(key(tag, id), sbn);
        }
        Bundle extras = notification.extras;
        String title = text(extras, Notification.EXTRA_TITLE);
        String text = text(extras, Notification.EXTRA_TEXT);
        if (text.isEmpty()) {
            text = text(extras, Notification.EXTRA_BIG_TEXT);
        }
        if (title.isEmpty() && text.isEmpty() && notification.tickerText != null) {
            text = notification.tickerText.toString();
        }
        String activity = activityOf(pkg, notification.contentIntent);
        byte[] icon = iconPng(notification);
        Control.reply(NotificationCodec.notifyLine(new NotificationCodec.Posted(pkg, id,
                tag != null ? tag : "", channelId != null ? channelId : "", importance, activity,
                title, text, icon)));
    }

    private static String text(Bundle extras, String key) {
        if (extras == null) {
            return "";
        }
        CharSequence cs = extras.getCharSequence(key);
        return cs != null ? cs.toString() : "";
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

    /**
     * The small icon (or, without one that is bytes, the large icon) as a
     * PNG when that is cheap: an icon made from PNG data is sent as it is, a
     * bitmap icon is compressed. A resource icon would need the app's
     * resources loaded in the system server; it is not sent yet.
     */
    private static byte[] iconPng(Notification n) {
        byte[] b = png(n.getSmallIcon());
        return b != null ? b : png(n.getLargeIcon());
    }

    private static byte[] png(Icon icon) {
        if (icon == null) {
            return null;
        }
        try {
            switch (icon.getType()) {
                case Icon.TYPE_DATA: {
                    byte[] data = Arrays.copyOfRange(icon.getDataBytes(), icon.getDataOffset(),
                            icon.getDataOffset() + icon.getDataLength());
                    return NotificationCodec.isPng(data) ? data : null;
                }
                case Icon.TYPE_BITMAP:
                case Icon.TYPE_ADAPTIVE_BITMAP: {
                    Bitmap bm = icon.getBitmap();
                    if (bm == null) {
                        return null;
                    }
                    ByteArrayOutputStream out = new ByteArrayOutputStream();
                    if (!bm.compress(Bitmap.CompressFormat.PNG, 100, out)) {
                        return null;
                    }
                    byte[] data = out.toByteArray();
                    return data.length <= NotificationCodec.MAX_ICON ? data : null;
                }
                default:
                    return null;
            }
        } catch (RuntimeException | LinkageError e) {
            // The graphics natives may be missing in the system server.
            Slog.w(TAG, "notification icon not converted: " + e);
            return null;
        }
    }

    @Override
    public void cancelNotificationWithTag(String pkg, String opPkg, String tag, int id,
            int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        StatusBarNotification removed;
        synchronized (this) {
            removed = app(pkg).active.remove(key(tag, id));
        }
        if (removed != null) {
            Control.reply(NotificationCodec.unnotifyLine(pkg, id, tag != null ? tag : ""));
        }
    }

    /**
     * {@code package-reset}: the package's notifications are removed from
     * Windows, its channels and groups forgotten (Android's
     * NotificationManagerService.clearData).
     */
    public Map<String, Integer> forgetPackage(String pkg) {
        AppState app;
        synchronized (this) {
            app = mApps.remove(pkg);
        }
        if (app == null) {
            return Map.of();
        }
        for (StatusBarNotification s : app.active.values()) {
            Control.reply(NotificationCodec.unnotifyLine(pkg, s.getId(),
                    s.getTag() != null ? s.getTag() : ""));
        }
        return Map.of("notifications", app.active.size(), "channels", app.channels.size());
    }

    @Override
    public void cancelAllNotifications(String pkg, int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        List<StatusBarNotification> removed;
        synchronized (this) {
            AppState app = app(pkg);
            removed = new ArrayList<>(app.active.values());
            app.active.clear();
        }
        for (StatusBarNotification s : removed) {
            Control.reply(NotificationCodec.unnotifyLine(pkg, s.getId(),
                    s.getTag() != null ? s.getTag() : ""));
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
            for (AppState a : mApps.values()) {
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
        int ms = duration == 1 /* Toast.LENGTH_LONG */ ? LONG_DELAY_MS : SHORT_DELAY_MS;
        Control.reply(NotificationCodec.toastLine(pkg, text.toString(), ms));
        if (callback != null) {
            try {
                callback.onToastShown();
            } catch (RemoteException e) {
                return true;
            }
            mToastTimer.schedule(new TimerTask() {
                @Override
                public void run() {
                    try {
                        callback.onToastHidden();
                    } catch (RemoteException e) {
                        // The app is gone.
                    }
                }
            }, ms);
        }
        return true;
    }

    @Override
    public boolean enqueueToast(String pkg, IBinder token, ITransientNotification callback,
            int duration, boolean isUiContext, int displayId) {
        // A custom-view toast is a window the app adds when asked to show
        // it; app windows of toasts are not mapped yet. Not shown.
        Missing.count(Binder.getCallingUid(), NAME + ".enqueueToast");
        Slog.w(TAG, pkg + ": custom-view toast not shown");
        return false;
    }

    @Override
    public void cancelToast(String pkg, IBinder token) {
        // A text toast goes after its duration; cancelling one early is not
        // passed to sysd yet.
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
    public boolean isNotificationPolicyAccessGranted(String pkg) {
        return false;
    }

    @Override
    public String getNotificationDelegate(String callingPkg) {
        return null;
    }

    @Override
    public boolean canNotifyAsPackage(String callingPkg, String targetPkg, int userId) {
        return false;
    }

    // --- channels ------------------------------------------------------------------

    @Override
    public void createNotificationChannels(String pkg, ParceledListSlice channelsList) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        @SuppressWarnings("unchecked")
        List<NotificationChannel> list = channelsList != null ? channelsList.getList() : List.of();
        synchronized (this) {
            AppState app = app(pkg);
            for (NotificationChannel ch : list) {
                if (ch == null || ch.getId() == null) {
                    throw new IllegalArgumentException("channel without an id");
                }
                NotificationChannel existing = app.channels.get(ch.getId());
                if (existing == null) {
                    app.channels.put(ch.getId(), ch);
                    continue;
                }
                // As Android: an app may rename a channel and change its
                // description and group; it may lower the importance only
                // while the user did not change it (no user changes here).
                existing.setName(ch.getName());
                existing.setDescription(ch.getDescription());
                if (ch.getGroup() != null) {
                    existing.setGroup(ch.getGroup());
                }
                if (ch.getImportance() < existing.getImportance()) {
                    existing.setImportance(ch.getImportance());
                }
            }
        }
    }

    @Override
    public NotificationChannel getNotificationChannel(String callingPkg, int userId, String pkg,
            String channelId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            return app(pkg).channels.get(channelId);
        }
    }

    @Override
    public ParceledListSlice getNotificationChannels(String callingPkg, String targetPkg,
            int userId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), targetPkg);
        synchronized (this) {
            return new ParceledListSlice<>(new ArrayList<>(app(targetPkg).channels.values()));
        }
    }

    @Override
    public void deleteNotificationChannel(String pkg, String channelId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        if (NotificationChannel.DEFAULT_CHANNEL_ID.equals(channelId)) {
            throw new IllegalArgumentException("Cannot delete default channel");
        }
        List<StatusBarNotification> removed = new ArrayList<>();
        synchronized (this) {
            AppState app = app(pkg);
            app.channels.remove(channelId);
            // Android cancels the channel's notifications with it.
            app.active.values().removeIf(s -> {
                if (channelId != null && channelId.equals(s.getNotification().getChannelId())) {
                    removed.add(s);
                    return true;
                }
                return false;
            });
        }
        for (StatusBarNotification s : removed) {
            Control.reply(NotificationCodec.unnotifyLine(pkg, s.getId(),
                    s.getTag() != null ? s.getTag() : ""));
        }
    }

    @Override
    public void createNotificationChannelGroups(String pkg, ParceledListSlice channelGroupList) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        @SuppressWarnings("unchecked")
        List<NotificationChannelGroup> list =
                channelGroupList != null ? channelGroupList.getList() : List.of();
        synchronized (this) {
            AppState app = app(pkg);
            for (NotificationChannelGroup g : list) {
                if (g == null || g.getId() == null) {
                    throw new IllegalArgumentException("channel group without an id");
                }
                app.groups.put(g.getId(), g);
            }
        }
    }

    @Override
    public NotificationChannelGroup getNotificationChannelGroup(String pkg, String groupId) {
        Callers.checkPackage(mControl, Binder.getCallingUid(), pkg);
        synchronized (this) {
            return app(pkg).groups.get(groupId);
        }
    }

    @Override
    public ParceledListSlice getNotificationChannelGroups(String pkg) {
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
            AppState app = app(pkg);
            app.groups.remove(groupId);
            for (NotificationChannel ch : app.channels.values()) {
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
