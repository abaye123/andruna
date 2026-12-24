package org.andruna.sockets;

import android.app.Service;
import android.content.Intent;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Binder;
import android.os.IBinder;
import android.os.Process;
import android.util.Log;
import java.io.File;
import java.io.FileDescriptor;
import java.io.FileInputStream;

/** Runs in {@code :peer} and answers at every kind of name. */
public class PeerService extends Service {
    @Override
    public void onCreate() {
        try {
            serve(new LocalServerSocket(MainActivity.JAVA));
            LocalSocket file = new LocalSocket();
            file.bind(new LocalSocketAddress(path(getFilesDir(), "java"),
                    LocalSocketAddress.Namespace.FILESYSTEM));
            serve(new LocalServerSocket(file.getFileDescriptor()));
            keep = file;
            for (int type : new int[] {Native.SEQPACKET, Native.DGRAM}) {
                for (String name : MainActivity.names(getFilesDir(), type)) {
                    String error = Native.serve(type, name);
                    if (error != null) {
                        throw new Exception(name + ": " + error);
                    }
                }
            }
        } catch (Exception e) {
            Log.w("LocalSockets", "sockets: failed in the service: " + e);
        }
    }

    /** Whose descriptor the server socket of the path uses. */
    private static LocalSocket keep;

    static String path(File dir, String name) {
        return new File(dir, name + ".sock").getPath();
    }

    private void serve(LocalServerSocket server) {
        Thread t = new Thread(() -> {
            try {
                while (true) {
                    LocalSocket s = server.accept();
                    byte[] b = new byte[100];
                    int n = s.getInputStream().read(b);
                    String text = new String(b, 0, Math.max(n, 0));
                    if (text.equals("die")) {
                        Process.killProcess(Process.myPid());
                    }
                    StringBuilder answer = new StringBuilder(
                            getPackageName() + " " + Process.myPid() + " heard " + text);
                    FileDescriptor[] fds = s.getAncillaryFileDescriptors();
                    if (fds != null) {
                        try (FileInputStream in = new FileInputStream(fds[0])) {
                            n = in.read(b);
                            answer.append(" and read ").append(new String(b, 0, Math.max(n, 0)));
                        }
                    }
                    answer.append(" from ").append(s.getPeerCredentials().getPid());
                    s.getOutputStream().write(answer.toString().getBytes());
                    s.close();
                }
            } catch (Exception e) {
                Log.w("LocalSockets", "sockets: failed in the peer: " + e);
            }
        });
        t.setDaemon(true);
        t.start();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return new Binder();
    }
}
