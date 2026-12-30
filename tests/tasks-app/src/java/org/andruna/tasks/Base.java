package org.andruna.tasks;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.KeyEvent;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/**
 * An activity that reports its callbacks ("tasks: home#1 resume") and takes
 * the test's commands as key presses. It does nothing about Back: that is
 * Android's default.
 */
abstract class Base extends Activity {
    static final String TAG = "AndrunaTasks";
    private static int sCreated;
    /** The home screen that stopped last. */
    private static Base sStopped;
    private static boolean sSlowDestroy;

    private String mName;

    static void say(String what) {
        Log.w(TAG, "tasks: " + what);
    }

    void report(String what) {
        say(mName + " " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String name = getClass().getSimpleName().replace("Activity", "").toLowerCase();
        mName = name + "#" + (++sCreated);
        TextView v = new TextView(this);
        v.setText(mName);
        v.setTextSize(32);
        v.setBackgroundColor(Color.WHITE);
        v.setFocusable(true);
        v.setFocusableInTouchMode(true);
        setContentView(v);
        v.requestFocus();
        report("create");
        report("pauses " + prefs().getInt("pauses", 0));
        if (state != null) {
            report("restored " + state.getString("name"));
        }
        if (getIntent().hasExtra("word")) {
            report("word " + getIntent().getStringExtra("word"));
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        report("new " + intent.getStringExtra("word"));
        ComponentName chosen = intent.getParcelableExtra(Intent.EXTRA_CHOSEN_COMPONENT,
                ComponentName.class);
        if (chosen != null) {
            report("chose " + chosen.getPackageName());
        }
    }

    /** A notification whose click opens {@link ThreadActivity} with a word. */
    private void post() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel("messages", "Messages",
                NotificationManager.IMPORTANCE_LOW));
        Intent thread = new Intent(this, ThreadActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP)
                .putExtra("word", "hello there");
        nm.notify("chat", 42, new Notification.Builder(this, "messages")
                .setSmallIcon(android.R.drawable.stat_notify_chat)
                .setContentTitle("Tasks")
                .setContentIntent(PendingIntent.getActivity(this, 0, thread,
                        PendingIntent.FLAG_IMMUTABLE))
                .build());
        report("posted " + nm.getActiveNotifications().length);
    }

    /** An activity of the other test app (tests/tasks-app/other). */
    private static Intent other(String name) {
        return new Intent().setClassName("org.andruna.other", "org.andruna.other." + name);
    }

    private static Intent text() {
        return new Intent(Intent.ACTION_SEND).setType("text/plain")
                .putExtra(Intent.EXTRA_TEXT, "a shared word");
    }

    private SharedPreferences prefs() {
        return getSharedPreferences("tasks", MODE_PRIVATE);
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        report("restart");
    }

    @Override
    protected void onResume() {
        super.onResume();
        Configuration c = getResources().getConfiguration();
        report("config " + c.getLocales().get(0).getLanguage() + " " + c.screenWidthDp + "x"
                + c.screenHeightDp);
        report("resume");
    }

    @Override
    protected void onPause() {
        report("pause");
        // Written by the time onStop returned, as Android promises.
        prefs().edit().putInt("pauses", prefs().getInt("pauses", 0) + 1).apply();
        super.onPause();
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putString("name", mName);
    }

    @Override
    protected void onStop() {
        report("stop");
        sStopped = this;
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        report("destroy finishing=" + isFinishing());
        if (sSlowDestroy) {
            SystemClock.sleep(2000);
        }
        super.onDestroy();
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        report("focus " + focused);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        report("result " + request + " " + result + " "
                + (data != null ? data.getStringExtra("from") : "-"));
        if (data != null && data.getData() != null) {
            report("reads " + NotesProvider.read(this, data.getData()));
        }
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        switch (code) {
            case KeyEvent.KEYCODE_D:
                startActivityForResult(new Intent(this, DetailActivity.class), 5);
                return true;
            case KeyEvent.KEYCODE_L:
                startActivity(new Intent(this, LoginActivity.class));
                return true;
            case KeyEvent.KEYCODE_F:
                finish();
                return true;
            case KeyEvent.KEYCODE_A:
                // Android refuses it to an activity with a result set.
                setResult(RESULT_CANCELED, null);
                finishAffinity();
                return true;
            case KeyEvent.KEYCODE_T:
                finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_B:
                report("moved " + moveTaskToBack(false));
                return true;
            case KeyEvent.KEYCODE_M:
                report("moved " + moveTaskToBack(true));
                return true;
            case KeyEvent.KEYCODE_N:
                // Finishes first: the next activity must not go back to it.
                finish();
                startActivity(new Intent(this, HomeActivity.class));
                return true;
            case KeyEvent.KEYCODE_S:
                startService(new Intent(this, TickService.class));
                return true;
            case KeyEvent.KEYCODE_O:
                startActivity(new Intent(this, OverlayActivity.class));
                return true;
            case KeyEvent.KEYCODE_C:
                startActivity(new Intent(this, SlowActivity.class));
                return true;
            case KeyEvent.KEYCODE_G:
                report("released " + sStopped.releaseInstance());
                return true;
            case KeyEvent.KEYCODE_W:
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("https://example.com/")));
                return true;
            case KeyEvent.KEYCODE_H:
                report("hangs");
                SystemClock.sleep(60_000);
                return true;
            case KeyEvent.KEYCODE_P:
                post();
                return true;
            case KeyEvent.KEYCODE_E:
                startActivityForResult(other("AnswerActivity").putExtra("word", "question"), 6);
                return true;
            case KeyEvent.KEYCODE_V: {
                // An address without its grant, and later, to the screen
                // that is open then, the same one with it.
                Intent reader = other("ReaderActivity").setData(NotesProvider.note("lunch"));
                startActivityForResult(reader, 7);
                getWindow().getDecorView().postDelayed(() -> startActivity(new Intent(reader)
                        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP
                                | Intent.FLAG_GRANT_READ_URI_PERMISSION)), 4_000);
                return true;
            }
            case KeyEvent.KEYCODE_U: {
                Uri secret = Uri.parse("content://org.andruna.other.notes/secret");
                report("type " + getContentResolver().getType(secret));
                startActivity(other("ReaderActivity").setData(secret)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION));
                return true;
            }
            case KeyEvent.KEYCODE_Y: {
                // What the user shares: a word. Hears which app was chosen.
                // Suggests an activity it may not start, by name and by action.
                Intent chosen = new Intent(this, getClass())
                        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                        .putExtra("word", "chosen");
                startActivityForResult(Intent.createChooser(text(), "Share a word",
                        PendingIntent.getActivity(this, 1, chosen,
                                PendingIntent.FLAG_MUTABLE).getIntentSender())
                        .putExtra(Intent.EXTRA_INITIAL_INTENTS, new Intent[] {
                                other("GuardedActivity"),
                                new Intent("org.andruna.other.GUARDED")}), 8);
                return true;
            }
            case KeyEvent.KEYCODE_Z:
                // An image, with the other app and Windows to take it.
                startActivity(Intent.createChooser(new Intent(Intent.ACTION_SEND)
                        .setType("image/png")
                        .putExtra(Intent.EXTRA_STREAM, NotesProvider.note("picture.png"))
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION), null)
                        .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {
                                new ComponentName(this, ShareActivity.class)}));
                return true;
            case KeyEvent.KEYCODE_2: {
                // Two files and a text with a subject, for no app: only
                // Windows is left. Hears what was chosen.
                Intent chosen = new Intent(this, getClass())
                        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                        .putExtra("word", "chosen");
                startActivityForResult(Intent.createChooser(
                        new Intent(Intent.ACTION_SEND_MULTIPLE)
                                .setType("*/*")
                                .putExtra(Intent.EXTRA_SUBJECT, "two notes")
                                .putExtra(Intent.EXTRA_TEXT, "with a text")
                                .putParcelableArrayListExtra(Intent.EXTRA_STREAM,
                                        new ArrayList<>(List.of(NotesProvider.note("lunch"),
                                                NotesProvider.note("picture.png")))),
                        null, PendingIntent.getActivity(this, 1, chosen,
                                PendingIntent.FLAG_MUTABLE).getIntentSender())
                        .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {
                                new ComponentName(this, ShareActivity.class),
                                other("ShareActivity").getComponent()}), 11);
                return true;
            }
            case KeyEvent.KEYCODE_3:
                // A file of the other app, which granted nothing.
                try {
                    startActivity(Intent.createChooser(new Intent(Intent.ACTION_SEND)
                            .setType("text/plain")
                            .putExtra(Intent.EXTRA_STREAM,
                                    Uri.parse("content://org.andruna.other.notes/secret")), null)
                            .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {
                                    new ComponentName(this, ShareActivity.class),
                                    other("ShareActivity").getComponent()}));
                    report("secret shared");
                } catch (SecurityException e) {
                    report("secret refused");
                }
                return true;
            case KeyEvent.KEYCODE_Q:
                // Without a chooser: the system asks, as two apps take it.
                report("resolves to " + text().resolveActivity(getPackageManager())
                        .getShortClassName());
                startActivityForResult(text(), 10);
                return true;
            case KeyEvent.KEYCODE_X:
                try {
                    startActivity(other("PrivateActivity"));
                    report("private opened");
                } catch (SecurityException e) {
                    report("private refused");
                }
                return true;
            case KeyEvent.KEYCODE_K:
                // Longer than the time Android lets an app that was just
                // left start another one.
                moveTaskToBack(true);
                getWindow().getDecorView().postDelayed(() -> {
                    startActivity(other("AnswerActivity"));
                    report("started behind");
                }, 12_000);
                return true;
            case KeyEvent.KEYCODE_I: {
                ActivityManager am = getSystemService(ActivityManager.class);
                ActivityManager.RecentTaskInfo t = am.getAppTasks().get(0).getTaskInfo();
                report("tasks " + am.getAppTasks().size() + " "
                        + am.getRunningTasks(10).get(0).topActivity.getShortClassName() + " "
                        + t.baseActivity.getShortClassName() + " " + t.numActivities + " "
                        + (t.taskId == getTaskId()));
                return true;
            }
            case KeyEvent.KEYCODE_J:
                getSystemService(ActivityManager.class).getAppTasks().get(0)
                        .finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_1:
                // Its window closes before its last activity is destroyed.
                sSlowDestroy = true;
                report("slow to destroy");
                return true;
            case KeyEvent.KEYCODE_R:
                report("root " + isTaskRoot() + " task " + (getTaskId() > 0));
                return true;
            case KeyEvent.KEYCODE_4: {
                // The home screen, as apps that go there on Back ask for it.
                Intent home = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                report("home resolves " + (home.resolveActivity(getPackageManager()) != null));
                startActivity(home);
                report("went home");
                return true;
            }
            case KeyEvent.KEYCODE_6:
                // The other order of N: the new screen is shown, on another
                // surface, before this one's window goes.
                startActivity(new Intent(this, HomeActivity.class));
                getWindow().getDecorView().postDelayed(this::finish, 1_000);
                return true;
            case KeyEvent.KEYCODE_0:
                // A dialog of a screen that is covered by then.
                new android.os.Handler(getMainLooper()).postDelayed(() -> {
                    NoticeActivity.showDialog(this);
                    report("late dialog");
                }, 12_000);
                return true;
            case KeyEvent.KEYCODE_5:
                startActivity(new Intent(this, FloatActivity.class));
                return true;
            case KeyEvent.KEYCODE_7:
                startActivity(new Intent(this, NoticeActivity.class));
                return true;
            case KeyEvent.KEYCODE_9: {
                // Up to the parent the manifest names, as NavUtils does it.
                Intent up = getParentActivityIntent();
                report("up recreate " + shouldUpRecreateTask(up));
                setResult(RESULT_OK, new Intent().putExtra("from", "up"));
                report("up " + navigateUpTo(up));
                return true;
            }
            default:
                return super.onKeyDown(code, event);
        }
    }
}
