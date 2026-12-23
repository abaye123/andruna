package org.andruna.lan;

import android.app.Activity;
import android.content.pm.PackageManager;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.os.Bundle;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Log;

import java.io.FileDescriptor;
import java.io.IOException;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * What an app targeting Android 17 sees of the local network, for
 * crates/andruna-sysd/tests/local_network.rs. It asks for the permission and
 * connects from two threads at once, then says whenever the outcome of its
 * ways to the local network changes: "lan: now ...". The addresses are of
 * nobody.
 */
public class MainActivity extends Activity {
    private static final String LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK";
    private static final byte[] NOBODY = {10, (byte) 255, (byte) 255, 1};
    private static final byte[] GROUP = {(byte) 239, (byte) 255, (byte) 255, (byte) 250};
    private static final int PORT = 9;

    private static void say(String s) {
        Log.w("LocalNetwork", "lan: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        say("start " + held());
        for (int i = 0; i < 2; i++) {
            new Thread(() -> say("first " + tcp(60_000))).start();
        }
        if (!held()) {
            requestPermissions(new String[] {LOCAL_NETWORK}, 1);
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        say("result " + (results.length > 0 ? results[0] : -9));
        new Thread(this::watch).start();
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (held()) {
            new Thread(this::watch).start();
        }
    }

    private boolean held() {
        return checkSelfPermission(LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED;
    }

    private void watch() {
        String said = "";
        while (!isDestroyed()) {
            String now = "held=" + held() + " tcp=" + tcp(1500) + " udp=" + udp(NOBODY)
                    + " group=" + udp(GROUP) + " os=" + os() + " nsd=" + nsd();
            if (!now.equals(said)) {
                said = now;
                say("now " + now);
            }
            try {
                Thread.sleep(200);
            } catch (InterruptedException e) {
                return;
            }
        }
    }

    /** "refused" when it failed at once, "slow" when nobody answered. */
    private static String tcp(int timeout) {
        long t = System.nanoTime();
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(InetAddress.getByAddress(NOBODY), PORT), timeout);
            return "connected";
        } catch (IOException e) {
            boolean fast = System.nanoTime() - t < 1_000_000_000L;
            return fast ? "refused" : "slow";
        }
    }

    private static String errno(Throwable e) {
        for (; e != null; e = e.getCause()) {
            if (e instanceof ErrnoException) {
                return OsConstants.errnoName(((ErrnoException) e).errno);
            }
        }
        return "?";
    }

    private static String udp(byte[] to) {
        try (DatagramSocket s = new DatagramSocket()) {
            s.send(new DatagramPacket(new byte[1], 1, InetAddress.getByAddress(to), PORT));
            return "sent";
        } catch (IOException e) {
            return errno(e);
        }
    }

    /** As native code: an IPv6 socket and the IPv4-mapped address. */
    private static String os() {
        try {
            FileDescriptor fd = Os.socket(OsConstants.AF_INET6, OsConstants.SOCK_DGRAM, 0);
            try {
                Os.sendto(fd, new byte[1], 0, 1, 0, InetAddress.getByAddress(NOBODY), PORT);
                return "sent";
            } finally {
                Os.close(fd);
            }
        } catch (ErrnoException | IOException e) {
            return errno(e);
        }
    }

    private String nsd() {
        NsdManager m = getSystemService(NsdManager.class);
        CountDownLatch done = new CountDownLatch(1);
        String[] r = {"none"};
        NsdManager.DiscoveryListener l = new NsdManager.DiscoveryListener() {
            @Override
            public void onDiscoveryStarted(String type) {
                r[0] = "started";
                done.countDown();
            }

            @Override
            public void onStartDiscoveryFailed(String type, int error) {
                r[0] = "failed" + error;
                done.countDown();
            }

            @Override
            public void onDiscoveryStopped(String type) {}

            @Override
            public void onStopDiscoveryFailed(String type, int error) {}

            @Override
            public void onServiceFound(NsdServiceInfo s) {}

            @Override
            public void onServiceLost(NsdServiceInfo s) {}
        };
        m.discoverServices("_andruna-test._tcp", NsdManager.PROTOCOL_DNS_SD, l);
        try {
            done.await(10, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            return "interrupted";
        }
        if (r[0].equals("started")) {
            m.stopServiceDiscovery(l);
        }
        return r[0];
    }
}
