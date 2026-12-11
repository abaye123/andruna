package org.andruna.server;

import android.app.Notification;
import android.app.NotificationManager;
import android.os.Bundle;
import android.service.notification.StatusBarNotification;

/** What a posted notification's line to sysd says (ADR 0096, 0200). */
final class NotificationLine {
    private NotificationLine() {}

    /**
     * The line of {@code sbn}, posted on a channel of {@code importance}
     * and opening {@code activity} (null: the launcher activity). Reads the
     * notification's images, also from the app's provider, so it is not
     * called on a Binder thread.
     */
    static String of(StatusBarNotification sbn, int importance, String activity,
            NotificationImages images) {
        Notification n = sbn.getNotification();
        String pkg = sbn.getPackageName();
        Bundle extras = n.extras != null ? n.extras : new Bundle();
        // A group's children, or its summary, can leave the alert to the
        // other (setGroupAlertBehavior; NotificationCompat's setSilent).
        if (n.suppressAlertingDueToGrouping()) {
            importance = Math.min(importance, NotificationManager.IMPORTANCE_LOW);
        }
        CharSequence title = extras.getCharSequence(Notification.EXTRA_TITLE);
        if (title == null || title.length() == 0) {
            title = extras.getCharSequence(Notification.EXTRA_TITLE_BIG);
        }
        boolean titled = title != null && title.length() > 0;
        NotificationCodec.Posted p = new NotificationCodec.Posted(pkg, sbn.getId(),
                sbn.getTag() != null ? sbn.getTag() : "",
                n.getChannelId() != null ? n.getChannelId() : "", importance, activity,
                titled ? title.toString() : "",
                NotificationText.body(extras.getCharSequence(Notification.EXTRA_TEXT),
                        extras.getCharSequence(Notification.EXTRA_BIG_TEXT),
                        extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES),
                        titled ? null : n.tickerText));
        p.smallIcon = images.icon(n.getSmallIcon(), pkg, sbn.getUid());
        p.largeIcon = images.icon(n.getLargeIcon(), pkg, sbn.getUid());
        p.color = n.color;
        CharSequence sub = extras.getCharSequence(Notification.EXTRA_SUB_TEXT);
        p.subText = sub != null ? sub.toString() : null;
        p.picture = images.picture(extras, pkg, sbn.getUid());
        p.progress = NotificationText.progress(extras.getInt(Notification.EXTRA_PROGRESS),
                extras.getInt(Notification.EXTRA_PROGRESS_MAX),
                extras.getBoolean(Notification.EXTRA_PROGRESS_INDETERMINATE));
        p.alertOnce = (n.flags & Notification.FLAG_ONLY_ALERT_ONCE) != 0;
        p.actions.addAll(NotificationActions.offered(n));
        return NotificationCodec.notifyLine(p);
    }
}
