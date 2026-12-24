package org.andruna.remote;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.AlarmManager;
import android.app.PendingIntent;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.view.KeyEvent;
import android.webkit.WebView;
import android.widget.TextView;

import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.channels.FileLock;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;

/** Uses the app's other processes from the main one, a key for each step. */
public class MainActivity extends Activity {
    private IBinder mService;
    private WebView mWeb;

    private final ServiceConnection mConnection = new ServiceConnection() {
        @Override
        public void onServiceConnected(ComponentName n, IBinder b) {
            mService = b;
            try {
                b.linkToDeath(() -> App.report("binder died"), 0);
            } catch (RemoteException e) {
                App.report("binder dead already");
            }
            App.report("connected");
        }

        @Override
        public void onServiceDisconnected(ComponentName n) {
            App.report("disconnected");
        }

        @Override
        public void onBindingDied(ComponentName n) {
            App.report("binding died");
        }
    };

    /** A binding of {@link IsolatedService}. */
    private final class Isolated implements ServiceConnection {
        final String mName;
        IBinder mBinder;

        Isolated(String name) {
            mName = name;
        }

        @Override
        public void onServiceConnected(ComponentName n, IBinder b) {
            mBinder = b;
            step("isolated", () -> {
                Parcel data = Parcel.obtain();
                Parcel r = Parcel.obtain();
                data.writeStrongBinder(new Binder() {
                    @Override
                    protected boolean onTransact(int c, Parcel d, Parcel reply, int f) {
                        reply.writeInt(Binder.getCallingUid());
                        return true;
                    }
                });
                b.transact(IsolatedService.WHO, data, r, 0);
                App.report("isolated " + mName + " in " + r.readInt() + " uid " + r.readInt()
                        + " seen " + r.readInt() + " isolated " + r.readInt() + " as "
                        + n.getClassName());
            });
        }

        @Override
        public void onServiceDisconnected(ComponentName n) {
            App.report("isolated " + mName + " disconnected");
        }
    }

    private final Isolated[] mIsolated = {
        new Isolated("first"), new Isolated("one"), new Isolated("two")
    };

    private void bindIsolated() throws IOException {
        getSharedPreferences("shared", MODE_PRIVATE).edit().putString("a", "b").commit();
        Intent i = to(IsolatedService.class, "bind");
        App.report("isolated bind " + bindService(i, mIsolated[0], Context.BIND_AUTO_CREATE)
                + " " + bindIsolatedService(i, Context.BIND_AUTO_CREATE, "one", getMainExecutor(),
                        mIsolated[1])
                + " " + bindIsolatedService(i, Context.BIND_AUTO_CREATE, "two", getMainExecutor(),
                        mIsolated[2]));
        App.report("isolated twin " + bindService(to(TwinService.class, "bind"), mConnection,
                Context.BIND_AUTO_CREATE));
        try {
            bindIsolatedService(to(RemoteService.class, "bind"), Context.BIND_AUTO_CREATE, "one",
                    getMainExecutor(), mIsolated[1]);
        } catch (IllegalArgumentException e) {
            App.report("isolated refused " + e.getMessage());
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Remote");
        setContentView(t);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        App.report("focus " + focus);
    }

    @Override
    protected void onResume() {
        super.onResume();
        App.report("resumed");
    }

    @Override
    protected void onPause() {
        super.onPause();
        App.report("paused");
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        App.report("page result " + request + " " + result + " from "
                + (data != null ? data.getIntExtra("pid", 0) : 0));
    }

    private Intent to(Class<?> c, String action) {
        return new Intent(action).setComponent(new ComponentName(this, c));
    }

    private interface Step {
        void run() throws Exception;
    }

    /** Off the main thread, as a step may wait for another process. */
    private void step(String name, Step s) {
        new Thread(() -> {
            try {
                s.run();
            } catch (Exception e) {
                App.report(name + " failed " + e);
            }
        }).start();
    }

    private Parcel ask(int code, IBinder with) throws RemoteException {
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        if (with != null) {
            data.writeStrongBinder(with);
        }
        mService.transact(code, data, reply, 0);
        return reply;
    }

    private int provider(String authority) {
        Bundle b = getContentResolver().call(Uri.parse("content://" + authority), "who", null,
                null);
        return b != null ? b.getInt("pid") : 0;
    }

    /** The app's other processes, as the system lists them. */
    private List<ActivityManager.RunningAppProcessInfo> others() {
        List<ActivityManager.RunningAppProcessInfo> l = new ArrayList<>(
                getSystemService(ActivityManager.class).getRunningAppProcesses());
        l.removeIf(p -> p.pid == Process.myPid());
        return l;
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        switch (code) {
            case KeyEvent.KEYCODE_S:
                startService(to(RemoteService.class, "first"));
                return true;
            case KeyEvent.KEYCODE_H:
                App.report("starts the other's service " + startService(new Intent()
                        .setClassName("org.andruna.remoteother",
                                "org.andruna.remoteother.OtherService")));
                return true;
            case KeyEvent.KEYCODE_B:
                App.report("bind " + bindService(to(RemoteService.class, "bind"), mConnection,
                        Context.BIND_AUTO_CREATE));
                return true;
            case KeyEvent.KEYCODE_U:
                unbindService(mConnection);
                App.report("unbound");
                return true;
            case KeyEvent.KEYCODE_Q:
                step("who", () -> {
                    Parcel r = ask(RemoteService.WHO, null);
                    App.report("who " + r.readInt() + " created " + r.readInt());
                });
                return true;
            case KeyEvent.KEYCODE_C:
                step("callback", () -> {
                    Binder mine = new Binder() {
                        @Override
                        protected boolean onTransact(int c, Parcel d, Parcel r, int f) {
                            r.writeInt(Process.myPid());
                            return true;
                        }
                    };
                    App.report("callback " + ask(RemoteService.CALL_BACK, mine).readInt());
                });
                return true;
            case KeyEvent.KEYCODE_D:
                step("die", () -> {
                    try {
                        ask(RemoteService.DIE, null);
                        App.report("call returned");
                    } catch (RemoteException x) {
                        App.report("call failed " + x.getClass().getSimpleName());
                    }
                });
                return true;
            case KeyEvent.KEYCODE_X:
                step("crash", () -> ask(RemoteService.CRASH, null));
                return true;
            case KeyEvent.KEYCODE_Z:
                step("stop", () -> ask(RemoteService.STOP, null));
                return true;
            case KeyEvent.KEYCODE_G:
                // Four components of two processes that do not run, at once.
                together(() -> startService(to(RemoteService.class, "together")),
                        () -> sendBroadcast(to(RemoteReceiver.class, "together")),
                        () -> App.report("provider in " + provider("org.andruna.remote.one")),
                        () -> startService(to(GlobalService.class, "together")),
                        () -> startService(to(GlobalService.class, "again")));
                return true;
            case KeyEvent.KEYCODE_O:
                sendOrderedBroadcast(to(RemoteReceiver.class, "ordered"), null,
                        new BroadcastReceiver() {
                            @Override
                            public void onReceive(Context c, Intent i) {
                                App.report("result " + getResultCode());
                            }
                        }, null, 0, null, null);
                return true;
            case KeyEvent.KEYCODE_P:
                step("provider", () -> App.report("provider in "
                        + provider("org.andruna.remote.one") + " each in "
                        + provider("org.andruna.remote.each")));
                return true;
            case KeyEvent.KEYCODE_I:
                step("isolated", this::bindIsolated);
                return true;
            case KeyEvent.KEYCODE_V:
                step("program", () -> App.report("program " + App.program()));
                return true;
            case KeyEvent.KEYCODE_T:
                step("tries", () -> {
                    Parcel data = Parcel.obtain();
                    data.writeString(getDataDir() + "/shared_prefs/shared.xml");
                    mIsolated[0].mBinder.transact(IsolatedService.TRY, data, Parcel.obtain(), 0);
                });
                return true;
            case KeyEvent.KEYCODE_N:
                for (Isolated c : mIsolated) {
                    unbindService(c);
                }
                App.report("isolated unbound");
                return true;
            case KeyEvent.KEYCODE_J:
                App.report("job scheduled " + getSystemService(JobScheduler.class).schedule(
                        new JobInfo.Builder(7, new ComponentName(this, RemoteJob.class))
                                .setOverrideDeadline(0).build()));
                return true;
            case KeyEvent.KEYCODE_L:
                step("list", () -> {
                    StringBuilder s = new StringBuilder("others");
                    for (ActivityManager.RunningAppProcessInfo p : others()) {
                        s.append(' ').append(p.processName).append('=').append(p.pid)
                                .append('=').append(App.cmdline(String.valueOf(p.pid)))
                                .append('=').append(p.uid == Process.myUid()
                                        && App.uid(p.pid) == Process.myUid());
                    }
                    App.report(s.toString());
                });
                return true;
            case KeyEvent.KEYCODE_Y:
                startActivity(new Intent(this, RestartPage.class)
                        .putExtra("main", Process.myPid())
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
                return true;
            case KeyEvent.KEYCODE_M:
                startService(new Intent(this, RestartService.class)
                        .putExtra("main", Process.myPid()));
                return true;
            case KeyEvent.KEYCODE_1:
                startActivity(RestartPage.fresh(this));
                Runtime.getRuntime().exit(0);
                return true;
            case KeyEvent.KEYCODE_2:
                getSystemService(AlarmManager.class).set(AlarmManager.RTC,
                        System.currentTimeMillis() + 100,
                        PendingIntent.getActivity(this, 0, RestartPage.fresh(this),
                                PendingIntent.FLAG_CANCEL_CURRENT
                                        | PendingIntent.FLAG_IMMUTABLE));
                System.exit(0);
                return true;
            case KeyEvent.KEYCODE_3:
                startActivity(new Intent(this, EndingPage.class).putExtra("ends", 1));
                return true;
            case KeyEvent.KEYCODE_4:
                startActivity(new Intent(this, EndingPage.class).putExtra("ends", 100));
                return true;
            case KeyEvent.KEYCODE_5:
                startActivity(new Intent(this, EndingPage.class).putExtra("throws", true));
                return true;
            case KeyEvent.KEYCODE_6:
                startActivity(new Intent(this, EndingPage.class).putExtra("anew", true));
                return true;
            case KeyEvent.KEYCODE_K:
                for (ActivityManager.RunningAppProcessInfo p : others()) {
                    App.report("kills " + p.pid);
                    Process.killProcess(p.pid);
                }
                return true;
            case KeyEvent.KEYCODE_E:
                getSystemService(ActivityManager.class).killBackgroundProcesses(getPackageName());
                App.report("asked to end the background processes");
                return true;
            case KeyEvent.KEYCODE_F:
                step("files", this::files);
                return true;
            case KeyEvent.KEYCODE_A:
                startActivityForResult(new Intent(this, PageActivity.class), 1);
                return true;
            case KeyEvent.KEYCODE_R:
                startActivityForResult(new Intent(this, RemotePage.class), 2);
                return true;
            case KeyEvent.KEYCODE_W:
                mWeb = new WebView(this);
                step("web", () -> App.report("web " + ask(RemoteService.WEB, null).readString()));
                return true;
            default:
                return super.onKeyDown(code, e);
        }
    }

    private void files() throws IOException, RemoteException {
        getSharedPreferences("shared", MODE_PRIVATE).edit()
                .putString("from", "main" + Process.myPid()).commit();
        try (RandomAccessFile f = new RandomAccessFile(new File(getFilesDir(), "lock"), "rw")) {
            try (FileLock l = f.getChannel().lock()) {
                App.report("files " + ask(RemoteService.FILES, null).readString());
            }
            App.report("files " + ask(RemoteService.FILES, null).readString());
        }
    }

    private void together(Step... steps) {
        CountDownLatch go = new CountDownLatch(1);
        for (Step s : steps) {
            step("together", () -> {
                go.await();
                s.run();
            });
        }
        go.countDown();
    }
}
