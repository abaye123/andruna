package org.andruna.grantclient;

import android.app.Service;
import android.content.Intent;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;

/** Answers the owner's questions about addresses, as this app. */
public class CheckService extends Service {
    private int mStarts;
    private int mLastId;

    @Override
    public synchronized int onStartCommand(Intent intent, int flags, int startId) {
        mStarts++;
        mLastId = startId;
        notifyAll();
        return START_NOT_STICKY;
    }

    private synchronized int started(int count) throws InterruptedException {
        long end = System.currentTimeMillis() + 20_000;
        while (mStarts < count && System.currentTimeMillis() < end) {
            wait(1000);
        }
        return mStarts >= count ? mLastId : -1;
    }

    private String answer(String op, Uri uri, int arg) throws Exception {
        switch (op) {
            case "read":
                return Reach.read(this, uri);
            case "write":
                return Reach.write(this, uri);
            case "part":
                return Reach.part(this, uri, arg);
            case "reliable":
                return Reach.reliable(this, uri);
            case "check":
                return "" + checkUriPermission(uri, Process.myPid(), Process.myUid(), arg);
            case "grant":
                grantUriPermission("org.andruna.grantowner", uri,
                        arg | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
                return "granted";
            case "take":
                getContentResolver().takePersistableUriPermission(uri, arg);
                return "" + getContentResolver().getPersistedUriPermissions().size();
            case "started":
                return "" + started(arg);
            case "stop":
                return "" + stopSelfResult(arg);
            default:
                return "unknown " + op;
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
                if (code != FIRST_CALL_TRANSACTION) {
                    return false;
                }
                String op = data.readString();
                Uri uri = Uri.parse(data.readString());
                int arg = data.readInt();
                long ident = clearCallingIdentity();
                try {
                    reply.writeString(answer(op, uri, arg));
                } catch (Exception e) {
                    reply.writeString(e.getClass().getSimpleName());
                } finally {
                    restoreCallingIdentity(ident);
                }
                return true;
            }
        };
    }
}
