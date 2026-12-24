package org.andruna.remote;

import android.app.Service;
import android.content.Intent;
import android.net.ConnectivityManager;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;

/** A service of an isolated process: says who it is and what it may do. */
public class IsolatedService extends Service {
    /** Its pid and uid; what {@code with} answers it. */
    static final int WHO = 1;
    /** Tries what an isolated process may not do. */
    static final int TRY = 2;

    private interface Try {
        Object run() throws Exception;
    }

    private static void attempt(String what, Try t) {
        String r;
        try {
            r = "gives " + t.run();
        } catch (Exception e) {
            r = "refused " + e.getClass().getSimpleName() + " " + e.getMessage();
        }
        App.report("tries " + what + " " + r);
    }

    private final Binder mBinder = new Binder() {
        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            switch (code) {
                case WHO: {
                    Parcel r = Parcel.obtain();
                    data.readStrongBinder().transact(1, Parcel.obtain(), r, 0);
                    reply.writeInt(Process.myPid());
                    reply.writeInt(Process.myUid());
                    // Who it is to the caller.
                    reply.writeInt(r.readInt());
                    reply.writeInt(Process.isIsolated() ? 1 : 0);
                    return true;
                }
                case TRY:
                    tries(data.readString());
                    return true;
                default:
                    return false;
            }
        }
    };

    private void tries(String file) {
        attempt("file", () -> {
            try (FileInputStream in = new FileInputStream(file)) {
                return in.read();
            }
        });
        attempt("write", () -> {
            try (FileOutputStream out = new FileOutputStream(new File(getFilesDir(), "own"))) {
                out.write(1);
                return "written";
            }
        });
        attempt("network", () -> {
            try (Socket s = new Socket()) {
                s.connect(new InetSocketAddress("192.0.2.1", 80), 2000);
                return "connected";
            }
        });
        attempt("service", () -> startService(new Intent(this, RemoteService.class)));
        attempt("provider", () -> getContentResolver().call(
                Uri.parse("content://org.andruna.remote.one"), "who", null, null));
        // Another process's provider: also not through the system.
        attempt("type", () -> getContentResolver().getType(
                Uri.parse("content://org.andruna.remote.one/x")));
        attempt("program", App::program);
        attempt("permission", () -> checkSelfPermission(android.Manifest.permission.INTERNET));
        attempt("connectivity", () -> getSystemService(ConnectivityManager.class));
        attempt("package", () -> getPackageManager().getApplicationInfo(getPackageName(), 0).uid);
        App.report("tried");
    }

    @Override
    public IBinder onBind(Intent i) {
        return mBinder;
    }

    @Override
    public void onDestroy() {
        App.report("destroyed");
    }
}
