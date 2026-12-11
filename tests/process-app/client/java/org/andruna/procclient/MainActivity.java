package org.andruna.procclient;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Log;
import android.view.KeyEvent;
import android.widget.TextView;

/**
 * Uses the other apps of this directory, a key for each step: S starts and
 * binds the counting service, E sends an event to the slow app and then to
 * the service's, B binds the slow app's service, Q asks the service for its
 * process and count, C asks the player for its count and R has it start its
 * service. What comes of it is reported ("proc: client ...").
 */
public class MainActivity extends Activity {
    private static final String SERVICE = "org.andruna.procservice";
    private static final String SLOW = "org.andruna.procslow";
    private static final String PLAYER = "org.andruna.procplayer";

    private IBinder mService;

    private static void report(String what) {
        Log.w("ProcClient", "proc: client " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView t = new TextView(this);
        t.setText("Client");
        setContentView(t);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        report("focus " + focus);
    }

    private static Intent to(String pkg, String cls) {
        return new Intent("first").setComponent(new ComponentName(pkg, pkg + "." + cls));
    }

    private final class Connection implements ServiceConnection {
        final String mName;

        Connection(String name) {
            mName = name;
        }

        @Override
        public void onServiceConnected(ComponentName n, IBinder service) {
            if (mName.equals("counter")) {
                mService = service;
            }
            report("connected " + mName);
        }

        @Override
        public void onServiceDisconnected(ComponentName n) {
            report("disconnected " + mName);
        }

        @Override
        public void onBindingDied(ComponentName n) {
            report("binding died " + mName);
        }
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        switch (code) {
            case KeyEvent.KEYCODE_S: {
                Intent i = to(SERVICE, "CounterService");
                startService(i);
                report("bind counter "
                        + bindService(i, new Connection("counter"), Context.BIND_AUTO_CREATE));
                return true;
            }
            case KeyEvent.KEYCODE_E:
                sendBroadcast(to(SLOW, "EventReceiver").putExtra("name", "one"));
                sendBroadcast(to(SERVICE, "EventReceiver").putExtra("name", "one"));
                report("sent");
                return true;
            case KeyEvent.KEYCODE_C:
            case KeyEvent.KEYCODE_R:
                sendBroadcast(to(PLAYER, "EventReceiver")
                        .putExtra("name", code == KeyEvent.KEYCODE_R ? "start" : "count"));
                return true;
            case KeyEvent.KEYCODE_B:
                report("bind idle " + bindService(to(SLOW, "IdleService"),
                        new Connection("idle"), Context.BIND_AUTO_CREATE));
                return true;
            case KeyEvent.KEYCODE_Q: {
                Parcel data = Parcel.obtain();
                Parcel reply = Parcel.obtain();
                try {
                    mService.transact(IBinder.FIRST_CALL_TRANSACTION, data, reply, 0);
                    report("counter " + reply.readInt() + " " + reply.readInt());
                } catch (RemoteException x) {
                    report("counter gone");
                }
                return true;
            }
            default:
                return super.onKeyDown(code, e);
        }
    }
}
