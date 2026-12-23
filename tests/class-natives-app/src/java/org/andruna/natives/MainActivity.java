package org.andruna.natives;

import android.app.Activity;
import android.hardware.SyncFence;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.AudioEffect;
import android.media.audiofx.AutomaticGainControl;
import android.media.audiofx.Equalizer;
import android.media.audiofx.NoiseSuppressor;
import android.media.audiofx.Visualizer;
import android.net.Credentials;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Bundle;
import android.os.MemoryFile;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.util.Log;
import android.view.InputDevice;
import android.view.MotionPredictor;

import java.io.File;
import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.time.Duration;
import java.util.Arrays;

/**
 * Public classes of the platform whose work is done by native methods of
 * their own: each is used as an app uses it, and what it answered is one
 * line in the log ("natives: ..."). A class without its natives gives an
 * UnsatisfiedLinkError, which the line then says.
 */
public class MainActivity extends Activity {
    private interface Step {
        String run() throws Exception;
    }

    private static void step(String name, Step s) {
        String line;
        try {
            line = s.run();
        } catch (Throwable t) {
            line = "threw " + t;
        }
        Log.w("ClassNatives", "natives: " + name + " " + line);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            run();
            Log.w("ClassNatives", "natives: ready");
        }, "natives").start();
        finish();
    }

    private void run() {
        // What a voice call library (WebRTC) asks before it records.
        step("effects", () -> {
            AudioEffect.Descriptor[] all = AudioEffect.queryEffects();
            return "listed " + all.length + " echo " + AcousticEchoCanceler.isAvailable()
                    + " noise " + NoiseSuppressor.isAvailable()
                    + " gain " + AutomaticGainControl.isAvailable();
        });
        // What a music player does for its own equalizer.
        step("equalizer", () -> "made " + new Equalizer(0, 0).getNumberOfBands());
        step("visualizer", () -> {
            int[] range = Visualizer.getCaptureSizeRange();
            String s = "sizes " + range[0] + " to " + range[1]
                    + " rate " + Visualizer.getMaxCaptureRate();
            try {
                new Visualizer(0);
                return s + " made";
            } catch (RuntimeException e) {
                return s + " " + e.getMessage();
            }
        });
        step("abstract socket", () -> {
            try (LocalServerSocket server = new LocalServerSocket("org.andruna.natives.test")) {
                return talk(server, server.getLocalSocketAddress());
            }
        });
        step("file socket", () -> {
            File f = new File(getFilesDir(), "test.sock");
            // An old socket file is in the way: binding replaces it.
            new FileOutputStream(f).close();
            LocalSocketAddress address = new LocalSocketAddress(
                    f.getPath(), LocalSocketAddress.Namespace.FILESYSTEM);
            try (LocalSocket bound = new LocalSocket()) {
                bound.bind(address);
                try (LocalServerSocket server = new LocalServerSocket(bound.getFileDescriptor())) {
                    return talk(server, address);
                }
            }
        });
        step("no socket", () -> {
            try (LocalSocket s = new LocalSocket()) {
                s.connect(new LocalSocketAddress("org.andruna.natives.nobody"));
                return "connected";
            } catch (IOException e) {
                return e.getMessage();
            }
        });
        step("memory file", () -> {
            MemoryFile m = new MemoryFile("natives", 8);
            m.writeBytes(new byte[] {1, 2, 3}, 0, 4, 3);
            byte[] read = new byte[8];
            int n = m.readBytes(read, 0, 0, 8);
            boolean before = m.allowPurging(true);
            boolean now = m.isPurgingAllowed();
            m.allowPurging(false);
            m.close();
            return "read " + n + " " + Arrays.toString(read) + " purging " + before + " " + now;
        });
        // A fence as it comes in a parcel. The kernel's fences come from
        // drivers; a pipe has their one property used here: it can be read
        // once what is waited for has happened.
        step("fence", () -> {
            ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
            Parcel p = Parcel.obtain();
            p.writeBoolean(true);
            p.writeFileDescriptor(pipe[0].getFileDescriptor());
            p.setDataPosition(0);
            SyncFence f = SyncFence.CREATOR.createFromParcel(p);
            p.recycle();
            String s = "valid " + f.isValid() + " early " + f.await(Duration.ofNanos(20));
            try (FileOutputStream o = new FileOutputStream(pipe[1].getFileDescriptor())) {
                o.write(1);
            }
            s += " signaled " + f.awaitForever() + " time " + f.getSignalTime();
            f.close();
            return s + " closed " + f.isValid();
        });
        step("predictor", () -> {
            MotionPredictor p = new MotionPredictor(this);
            return "available " + p.isPredictionAvailable(0, InputDevice.SOURCE_TOUCHSCREEN)
                    + " predicted " + p.predict(System.nanoTime());
        });
        // android.os.SELinux, which terminals and root checkers read.
        step("selinux", () -> {
            Class<?> c = Class.forName("android.os.SELinux");
            return "enabled " + c.getMethod("isSELinuxEnabled").invoke(null)
                    + " enforced " + c.getMethod("isSELinuxEnforced").invoke(null)
                    + " context " + c.getMethod("getContext").invoke(null);
        });
    }

    /**
     * A client that sends bytes and a file's descriptor, and the server's
     * answer: what arrived, and who the client is.
     */
    private String talk(LocalServerSocket server, LocalSocketAddress address) throws Exception {
        File f = new File(getFilesDir(), "sent.txt");
        try (FileOutputStream o = new FileOutputStream(f)) {
            o.write("file".getBytes());
        }
        String[] client = new String[1];
        Thread t = new Thread(() -> {
            try (LocalSocket s = new LocalSocket();
                    FileInputStream in = new FileInputStream(f)) {
                s.connect(address);
                s.setFileDescriptorsForSend(new FileDescriptor[] {in.getFD()});
                s.getOutputStream().write("hello".getBytes());
                s.shutdownOutput();
                client[0] = "answer " + text(s.getInputStream());
            } catch (Throwable e) {
                client[0] = "threw " + e;
            }
        }, "client");
        t.start();
        String got;
        try (LocalSocket s = server.accept()) {
            byte[] b = new byte[5];
            int n = s.getInputStream().read(b, 0, 5);
            FileDescriptor[] fds = s.getAncillaryFileDescriptors();
            String sent;
            try (FileInputStream in = new FileInputStream(fds[0])) {
                sent = text(in);
            }
            Credentials c = s.getPeerCredentials();
            got = "got " + new String(b, 0, n) + " descriptors " + fds.length + " " + sent
                    + " end " + s.getInputStream().read()
                    + " peer " + (c.getPid() == Process.myPid()) + " "
                    + (c.getUid() == Process.myUid());
            s.getOutputStream().write('o');
            s.getOutputStream().write("k".getBytes());
        }
        t.join();
        return got + " " + client[0];
    }

    private static String text(InputStream in) throws IOException {
        StringBuilder s = new StringBuilder();
        for (int c = in.read(); c >= 0; c = in.read()) {
            s.append((char) c);
        }
        return s.toString();
    }
}
