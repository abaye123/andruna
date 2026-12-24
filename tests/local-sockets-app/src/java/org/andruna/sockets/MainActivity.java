package org.andruna.sockets;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.system.Os;
import android.util.Log;
import java.io.BufferedReader;
import java.io.File;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Talks to PeerService in the app's other process over named local sockets,
 * and prints what came of it. A second package is made from the same
 * sources: its names are the same.
 */
public class MainActivity extends Activity {
    static final String JAVA = "org.andruna.same";

    /** Held to the end, for the other package to meet or not. */
    private static LocalServerSocket held;

    static String[] names(File dir, int type) {
        return new String[] {
            "@org.andruna.native." + type, PeerService.path(dir, "native" + type)
        };
    }

    private static void say(String line) {
        Log.w("LocalSockets", "sockets: " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                run();
                say("ready");
            } catch (Throwable t) {
                say("failed: " + t);
            }
            // Not before: without an activity this process is one of three
            // that nobody needs, and only two of an app are kept.
            runOnUiThread(this::finish);
        }).start();
    }

    static LocalSocketAddress address(String name) {
        return new LocalSocketAddress(name);
    }

    /** Binds {@code service}, which has to answer. */
    private static IBinder bind(Context app, Class<?> service, ServiceConnection[] kept)
            throws Exception {
        CountDownLatch bound = new CountDownLatch(1);
        IBinder[] binder = new IBinder[1];
        kept[0] = new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder b) {
                binder[0] = b;
                bound.countDown();
            }

            @Override
            public void onServiceDisconnected(ComponentName name) {}
        };
        app.bindService(new Intent(app, service), kept[0], Context.BIND_AUTO_CREATE);
        if (!bound.await(90, TimeUnit.SECONDS)) {
            throw new Exception(service + " did not start");
        }
        return binder[0];
    }

    /** What an isolated service gets at the names, while the other process answers there. */
    private void stranger(Context app) throws Exception {
        ServiceConnection[] kept = new ServiceConnection[1];
        IBinder b = bind(app, StrangerService.class, kept);
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        data.writeString(PeerService.path(getFilesDir(), "java"));
        b.transact(StrangerService.TRY, data, reply, 0);
        for (String line : reply.createStringArray()) {
            say("stranger " + line);
        }
        // Nor does the app reach the stranger's.
        say("to the stranger " + talk(address(StrangerService.NAME), "x", null));
        app.unbindService(kept[0]);
    }

    /** What a connection to {@code a} says to {@code text}. */
    static String talk(LocalSocketAddress a, String text, FileDescriptor fd) {
        try (LocalSocket s = new LocalSocket()) {
            s.connect(a);
            if (fd != null) {
                s.setFileDescriptorsForSend(new FileDescriptor[] {fd});
            }
            s.getOutputStream().write(text.getBytes());
            int peer = s.getPeerCredentials().getPid();
            boolean uid = s.getPeerCredentials().getUid() == Process.myUid();
            byte[] b = new byte[300];
            int n = s.getInputStream().read(b);
            String got = n < 0 ? "the end" : new String(b, 0, n);
            return tidy(got, peer) + " uid " + uid;
        } catch (IOException e) {
            return e.getMessage();
        }
    }

    /** The answer with its process ids as what they are. */
    private static String tidy(String got, int peer) {
        String me = " from " + Process.myPid();
        if (peer == Process.myPid()) {
            return "it is this process: " + got;
        }
        return got.replace(" " + peer + " ", " PEER ").replace(me, " from ME");
    }

    private void run() throws Exception {
        say("before " + talk(address(JAVA), "x", null));

        ServiceConnection[] kept = new ServiceConnection[1];
        // Not the activity's: that one is finished.
        Context app = getApplicationContext();
        bind(app, PeerService.class, kept);

        File file = new File(getFilesDir(), "sent");
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write("a file".getBytes());
        }
        LocalSocketAddress path = new LocalSocketAddress(PeerService.path(getFilesDir(), "java"),
                LocalSocketAddress.Namespace.FILESYSTEM);
        for (LocalSocketAddress a : new LocalSocketAddress[] {address(JAVA), path}) {
            try (ParcelFileDescriptor fd =
                    ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)) {
                say("java " + a.getNamespace() + " "
                        + talk(a, "hello", fd.getFileDescriptor()));
            }
        }
        try {
            new LocalServerSocket(JAVA).close();
            say("taken twice");
        } catch (IOException e) {
            say("second bind " + e.getMessage());
        }

        for (int type : new int[] {Native.SEQPACKET, Native.DGRAM}) {
            for (String name : names(getFilesDir(), type)) {
                try (ParcelFileDescriptor fd =
                        ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)) {
                    say("native " + type + (name.startsWith("@") ? " abstract " : " path ")
                            + Native.talk(type, name, "hi", fd.getFd()));
                }
                say("program " + type + (name.startsWith("@") ? " abstract " : " path ")
                        + program(type, name));
            }
        }

        stranger(app);

        // The other process ends, and its names with it. Nothing asks for
        // the service any more, so it does not come back.
        app.unbindService(kept[0]);
        say("dies " + talk(address(JAVA), "die", null));
        say("after " + talk(address(JAVA), "x", null));
        say("path after " + talk(path, "x", null));
        Os.remove(PeerService.path(getFilesDir(), "java"));
        say("path removed " + talk(path, "x", null));
        held = new LocalServerSocket(JAVA);
        say("taken again");
    }

    /** What the same native code says as a program of its own. */
    private String program(int type, String name) throws Exception {
        String exe = getApplicationInfo().nativeLibraryDir + "/liblocaltalk.so";
        java.lang.Process p = new ProcessBuilder(exe, Integer.toString(type), name)
                .redirectErrorStream(true).start();
        BufferedReader out = new BufferedReader(new InputStreamReader(p.getInputStream()));
        String line = out.readLine();
        return line + " exit " + p.waitFor();
    }
}
