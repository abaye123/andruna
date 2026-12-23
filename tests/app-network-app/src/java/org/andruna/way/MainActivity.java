package org.andruna.way;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.Proxy;
import android.net.ProxyInfo;
import android.os.Bundle;
import android.system.ErrnoException;
import android.system.OsConstants;
import android.util.Log;

import java.io.InputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URL;

/**
 * The app of crates/andruna-sysd/tests/app_network.rs (ADR 0250): says
 * again and again which proxy and network it has and what its connections
 * do. "way: now ..." is said when something changed.
 */
public class MainActivity extends Activity {
    private static final String TAG = "WayTest";

    private ConnectivityManager mCm;
    private volatile String mRequested = "none";
    private volatile String mBroadcast = "none";

    private static void report(String s) {
        Log.w(TAG, "way: " + s);
    }

    private static String of(ProxyInfo p) {
        return p == null ? "none" : p.getPacFileUrl() != null
                && !android.net.Uri.EMPTY.equals(p.getPacFileUrl()) ? "pac"
                : p.getHost() + ":" + p.getPort();
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mCm = getSystemService(ConnectivityManager.class);
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                mBroadcast = of(i.getParcelableExtra("android.intent.extra.PROXY_INFO", ProxyInfo.class));
            }
        }, new IntentFilter(Proxy.PROXY_CHANGE_ACTION));
        mCm.requestNetwork(new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .build(), new ConnectivityManager.NetworkCallback() {
            @Override
            public void onAvailable(Network n) {
                mRequested = n.toString();
            }

            @Override
            public void onLost(Network n) {
                mRequested = "lost";
            }
        });
        new Thread(() -> {
            String last = "";
            while (true) {
                String now;
                try {
                    now = state();
                } catch (Throwable e) {
                    now = "failed " + e;
                }
                if (!now.equals(last)) {
                    report("now " + now);
                    last = now;
                }
                try {
                    Thread.sleep(150);
                } catch (InterruptedException e) {
                    return;
                }
            }
        }, "way").start();
    }

    private String state() {
        Network n = mCm.getActiveNetwork();
        LinkProperties lp = mCm.getLinkProperties(n);
        ProxyInfo p = mCm.getDefaultProxy();
        return "proxy=" + of(p) + " link=" + (lp != null ? of(lp.getHttpProxy()) : "null")
                + " property=" + System.getProperty("http.proxyHost") + " told=" + mBroadcast
                + " net=" + n + " requested=" + mRequested
                + " all=" + mCm.getAllNetworks().length
                // A host without an address: only a proxy can reach it.
                + " http=" + http(p != null)
                + " tcp=" + tcp() + " udp=" + udp()
                + " bind=" + bind();
    }

    private static String http(boolean proxy) {
        if (!proxy) {
            return "-";
        }
        try {
            HttpURLConnection c = (HttpURLConnection) new URL("http://site.invalid/x")
                    .openConnection();
            c.setConnectTimeout(5000);
            c.setReadTimeout(5000);
            c.setUseCaches(false);
            int code = c.getResponseCode();
            if (code != 200) {
                return Integer.toString(code);
            }
            try (InputStream in = c.getInputStream()) {
                return new String(in.readAllBytes());
            }
        } catch (Throwable e) {
            return "failed";
        }
    }

    private static String error(Throwable e) {
        for (Throwable t = e; t != null; t = t.getCause()) {
            if (t instanceof ErrnoException) {
                return OsConstants.errnoName(((ErrnoException) t).errno);
            }
        }
        return e.getClass().getSimpleName();
    }

    /** An address nobody has (TEST-NET-1). */
    private static String tcp() {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("192.0.2.1", 9), 50);
            return "connected";
        } catch (Throwable e) {
            return error(e);
        }
    }

    private static String udp() {
        try (DatagramSocket s = new DatagramSocket()) {
            s.send(new DatagramPacket(new byte[1], 1, InetAddress.getByName("192.0.2.1"), 9));
            return "sent";
        } catch (Throwable e) {
            return error(e);
        }
    }

    /** Binds a socket to each network the app sees. */
    private String bind() {
        StringBuilder out = new StringBuilder();
        for (Network n : mCm.getAllNetworks()) {
            out.append(out.length() > 0 ? "," : "");
            try (DatagramSocket s = new DatagramSocket()) {
                n.bindSocket(s);
                out.append("ok");
            } catch (Throwable e) {
                out.append(error(e));
            }
        }
        return out.length() > 0 ? out.toString() : "-";
    }
}
