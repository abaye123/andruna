package org.andruna.documents;

import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.net.Uri;
import android.view.KeyEvent;

import java.util.List;

/** The list of documents: a key for each way to open or reach one. */
public class HomeActivity extends Base {
    @Override
    String name() {
        return "home";
    }

    private static String document(ActivityManager.AppTask t) {
        Uri data = t.getTaskInfo().baseIntent.getData();
        return data != null ? data.getSchemeSpecificPart() : "home";
    }

    private ActivityManager.AppTask task(String document) {
        for (ActivityManager.AppTask t :
                getSystemService(ActivityManager.class).getAppTasks()) {
            if (document(t).equals(document)) {
                return t;
            }
        }
        report("has no task " + document);
        return null;
    }

    @Override
    boolean pressed(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_A:
                startActivity(DocumentActivity.of(this, "a", 0));
                return true;
            case KeyEvent.KEYCODE_B:
                startActivity(DocumentActivity.of(this, "b", 0));
                return true;
            case KeyEvent.KEYCODE_S:
                startActivity(DocumentActivity.of(this, "slow", 0));
                return true;
            case KeyEvent.KEYCODE_M:
                // Another window of the same document.
                startActivity(DocumentActivity.of(this, "a", Intent.FLAG_ACTIVITY_MULTIPLE_TASK));
                return true;
            case KeyEvent.KEYCODE_D:
                startActivity(new Intent(this, AlwaysActivity.class));
                return true;
            case KeyEvent.KEYCODE_O:
                startActivity(new Intent(this, OnlyActivity.class));
                return true;
            case KeyEvent.KEYCODE_P:
                startActivity(new Intent(this, PageActivity.class));
                return true;
            case KeyEvent.KEYCODE_W:
                startActivity(new Intent(this, PageActivity.class)
                        .putExtra(PageActivity.SLOW_MS, 1000));
                return true;
            case KeyEvent.KEYCODE_L: {
                List<ActivityManager.AppTask> all =
                        getSystemService(ActivityManager.class).getAppTasks();
                StringBuilder s = new StringBuilder("tasks");
                for (ActivityManager.AppTask t : all) {
                    s.append(' ').append(document(t)).append('=')
                            .append(t.getTaskInfo().numActivities);
                }
                report(s.toString());
                return true;
            }
            case KeyEvent.KEYCODE_G:
                report("saved " + getSharedPreferences("saved", MODE_PRIVATE).getAll().keySet());
                return true;
            case KeyEvent.KEYCODE_F: {
                ActivityManager.AppTask t = task("a");
                if (t != null) t.moveToFront();
                return true;
            }
            case KeyEvent.KEYCODE_X: {
                ActivityManager.AppTask t = task("b");
                if (t != null) t.finishAndRemoveTask();
                return true;
            }
            case KeyEvent.KEYCODE_N: {
                NotificationManager m = getSystemService(NotificationManager.class);
                m.createNotificationChannel(new NotificationChannel("c", "Documents",
                        NotificationManager.IMPORTANCE_LOW));
                m.notify("doc", 7, new Notification.Builder(this, "c")
                        .setSmallIcon(android.R.drawable.ic_menu_edit)
                        .setContentTitle("Document a")
                        .setContentIntent(PendingIntent.getActivity(this, 0,
                                DocumentActivity.of(this, "a", 0),
                                PendingIntent.FLAG_IMMUTABLE))
                        .build());
                report("notified");
                return true;
            }
            default:
                return false;
        }
    }
}
