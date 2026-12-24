package org.andruna.sockets;

import android.app.Service;
import android.content.Intent;
import android.net.LocalServerSocket;
import android.net.LocalSocketAddress;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import java.io.IOException;

/** An isolated service, which tries the names of its app's sockets. */
public class StrangerService extends Service {
    /** The path of a socket in, what came of each attempt out. */
    static final int TRY = 1;
    /** A name of its own. */
    static final String NAME = "org.andruna.stranger";

    /** Held while the app looks for them. */
    private LocalServerSocket mOwn;
    private LocalServerSocket mSame;

    private String[] tries(String path) {
        return new String[] {
            "isolated " + Process.isIsolated(),
            "abstract " + MainActivity.talk(MainActivity.address(MainActivity.JAVA), "x", null),
            "path " + MainActivity.talk(new LocalSocketAddress(path,
                    LocalSocketAddress.Namespace.FILESYSTEM), "x", null),
            "own " + own(),
        };
    }

    /** The app's name is free here: it is another one. */
    private String own() {
        try {
            mOwn = new LocalServerSocket(NAME);
            mSame = new LocalServerSocket(MainActivity.JAVA);
            return "bound";
        } catch (IOException e) {
            return e.getMessage();
        }
    }

    private final Binder mBinder = new Binder() {
        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
            if (code != TRY) {
                return false;
            }
            reply.writeStringArray(tries(data.readString()));
            return true;
        }
    };

    @Override
    public IBinder onBind(Intent intent) {
        return mBinder;
    }
}
