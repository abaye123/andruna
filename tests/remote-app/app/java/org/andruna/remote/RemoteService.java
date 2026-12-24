package org.andruna.remote;

import android.app.Service;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Binder;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.webkit.WebView;

import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.channels.FileLock;

/** A sticky service in {@code :remote}; its binder does what the code asks. */
public class RemoteService extends Service {
    /** Answers the pid and how often the service was created in this process. */
    static final int WHO = IBinder.FIRST_CALL_TRANSACTION;
    /** Ends the process in the middle of the call. */
    static final int DIE = WHO + 1;
    /** Throws on the main thread. */
    static final int CRASH = WHO + 2;
    /** Calls the binder in the parcel, which is the main process's. */
    static final int CALL_BACK = WHO + 3;
    /** Whether the lock another process holds is free, and what it wrote. */
    static final int FILES = WHO + 4;
    /** Makes a WebView; answers what came of it. */
    static final int WEB = WHO + 5;
    /** Stops itself. */
    static final int STOP = WHO + 6;

    private static int sCreated;

    @Override
    public void onCreate() {
        sCreated++;
        App.report("service created " + sCreated);
    }

    @Override
    public int onStartCommand(Intent i, int flags, int startId) {
        App.report("service start " + (i != null ? i.getAction() : "none"));
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        App.report("service destroyed");
    }

    @Override
    public IBinder onBind(Intent i) {
        App.report("service bound");
        return new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                    throws RemoteException {
                switch (code) {
                    case WHO:
                        reply.writeInt(Process.myPid());
                        reply.writeInt(sCreated);
                        return true;
                    case DIE:
                        SystemClock.sleep(300);
                        Process.killProcess(Process.myPid());
                        return true;
                    case CRASH:
                        new Handler(Looper.getMainLooper()).post(() -> {
                            throw new IllegalStateException("asked to crash");
                        });
                        return true;
                    case CALL_BACK: {
                        Parcel d = Parcel.obtain();
                        Parcel r = Parcel.obtain();
                        data.readStrongBinder().transact(WHO, d, r, 0);
                        reply.writeInt(r.readInt());
                        return true;
                    }
                    case FILES:
                        reply.writeString(files());
                        return true;
                    case WEB:
                        reply.writeString(web());
                        return true;
                    case STOP:
                        stopSelf();
                        return true;
                    default:
                        return super.onTransact(code, data, reply, flags);
                }
            }
        };
    }

    private String files() {
        String lock;
        try (RandomAccessFile f = new RandomAccessFile(new File(getFilesDir(), "lock"), "rw")) {
            FileLock l = f.getChannel().tryLock();
            lock = l == null ? "held" : "free";
        } catch (IOException e) {
            lock = e.toString();
        }
        SharedPreferences p = getSharedPreferences("shared", MODE_PRIVATE);
        return lock + " " + p.getString("from", "nothing");
    }

    private String web() {
        String[] out = {"nothing in 30 s"};
        Object done = new Object();
        synchronized (done) {
            new Handler(Looper.getMainLooper()).post(() -> {
                String r;
                try {
                    new WebView(this).destroy();
                    r = "a WebView";
                } catch (RuntimeException e) {
                    r = String.valueOf(e.getMessage());
                }
                synchronized (done) {
                    out[0] = r;
                    done.notifyAll();
                }
            });
            try {
                done.wait(30_000);
            } catch (InterruptedException e) {
                // The answer says that nothing came.
            }
            return out[0];
        }
    }
}
