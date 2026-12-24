package org.andruna.lamp;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.net.ConnectivityManager;
import android.net.DhcpInfo;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.wifi.ScanResult;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.net.wifi.WifiNetworkSpecifier;
import android.net.wifi.WifiNetworkSuggestion;
import android.os.Bundle;
import android.os.PatternMatcher;
import android.system.ErrnoException;
import android.system.OsConstants;
import android.util.Log;

import java.io.File;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.file.Files;
import java.util.List;
import java.util.TreeSet;

/**
 * The app of crates/andruna-sysd/tests/wifi_app.rs (ADR 0267): does what
 * the test writes to files/command ("number word arguments"), and says what
 * came of it as "lamp: number result".
 */
public class MainActivity extends Activity {
    private static final String TAG = "LampTest";

    private ConnectivityManager mCm;
    private WifiManager mWifi;
    private ConnectivityManager.NetworkCallback mCallback;
    private volatile Network mNetwork;

    private static void report(String s) {
        Log.w(TAG, "lamp: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mCm = getSystemService(ConnectivityManager.class);
        mWifi = getSystemService(WifiManager.class);
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                report("broadcast scanned=" + i.getBooleanExtra(
                        WifiManager.EXTRA_RESULTS_UPDATED, false));
            }
        }, new IntentFilter(WifiManager.SCAN_RESULTS_AVAILABLE_ACTION));
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                report("broadcast state=" + i.getIntExtra(WifiManager.EXTRA_WIFI_STATE, -1));
            }
        }, new IntentFilter(WifiManager.WIFI_STATE_CHANGED_ACTION));
        File command = new File(getFilesDir(), "command");
        new Thread(() -> {
            String last = "";
            report("ready");
            while (true) {
                try {
                    String now = command.exists() ? new String(
                            Files.readAllBytes(command.toPath())) : "";
                    // The last character says that it was written in full.
                    if (now.endsWith(".") && !now.equals(last)) {
                        last = now;
                        String[] w = now.substring(0, now.length() - 1).split(" ");
                        String r;
                        try {
                            r = run(w);
                        } catch (Throwable e) {
                            r = "threw " + e;
                        }
                        report(w[0] + " " + r);
                    }
                    Thread.sleep(50);
                } catch (Exception e) {
                    report("failed " + e);
                    return;
                }
            }
        }, "commands").start();
    }

    private static String info(WifiInfo i) {
        return i == null ? "none" : "ssid=" + i.getSSID() + " bssid=" + i.getBSSID()
                + " rssi=" + i.getRssi() + " mhz=" + i.getFrequency() + " id=" + i.getNetworkId();
    }

    private String run(String[] w) throws Exception {
        switch (w[1]) {
            case "state": {
                DhcpInfo d = mWifi.getDhcpInfo();
                return "enabled=" + mWifi.isWifiEnabled() + " " + info(mWifi.getConnectionInfo())
                        + " ip=" + Integer.toHexString(d.ipAddress);
            }
            case "scan":
                return "started=" + mWifi.startScan();
            case "results": {
                TreeSet<String> out = new TreeSet<>();
                for (ScanResult r : mWifi.getScanResults()) {
                    out.add(r.SSID + "/" + r.BSSID + "/" + r.level + "/" + r.capabilities + "/"
                            + r.getInformationElements().size());
                }
                return "results=" + out;
            }
            case "request":
                request(w[2], w.length > 3 ? w[3] : null);
                return "asked";
            case "sockets":
                return "sockets=" + sockets();
            case "all":
                return "all=" + mCm.getAllNetworks().length + " active=" + mCm.getActiveNetwork();
            case "release":
                mCm.unregisterNetworkCallback(mCallback);
                mNetwork = null;
                return "released";
            case "suggest":
                return "suggested=" + mWifi.addNetworkSuggestions(List.of(
                        new WifiNetworkSuggestion.Builder().setSsid(w[2]).build()));
            case "unsuggest":
                return "removed=" + mWifi.removeNetworkSuggestions(List.of());
            case "add": {
                WifiConfiguration c = new WifiConfiguration();
                c.SSID = "\"" + w[2] + "\"";
                if (w.length > 3) {
                    c.preSharedKey = "\"" + w[3] + "\"";
                } else {
                    c.allowedKeyManagement.set(WifiConfiguration.KeyMgmt.NONE);
                }
                return "added=" + mWifi.addNetwork(c);
            }
            case "enable":
                return "enabled=" + mWifi.enableNetwork(Integer.parseInt(w[2]), true);
            case "configured": {
                TreeSet<String> out = new TreeSet<>();
                List<WifiConfiguration> l = mWifi.getConfiguredNetworks();
                if (l != null) {
                    for (WifiConfiguration c : l) {
                        out.add(c.networkId + "/" + c.SSID + "/" + c.preSharedKey + "/" + c.status);
                    }
                }
                return "configured=" + out;
            }
            case "disconnect":
                return "disconnected=" + mWifi.disconnect();
            case "die":
                android.os.Process.killProcess(android.os.Process.myPid());
                return "alive";
            default:
                return "unknown";
        }
    }

    /** {@code name} with a star at the end is a prefix. */
    private void request(String name, String key) {
        WifiNetworkSpecifier.Builder b = new WifiNetworkSpecifier.Builder();
        if (name.endsWith("*")) {
            b.setSsidPattern(new PatternMatcher(name.substring(0, name.length() - 1),
                    PatternMatcher.PATTERN_PREFIX));
        } else {
            b.setSsid(name);
        }
        if (key != null) {
            b.setWpa2Passphrase(key);
        }
        mCallback = new ConnectivityManager.NetworkCallback(
                ConnectivityManager.NetworkCallback.FLAG_INCLUDE_LOCATION_INFO) {
            @Override
            public void onAvailable(Network n) {
                mNetwork = n;
            }

            @Override
            public void onCapabilitiesChanged(Network n, NetworkCapabilities c) {
                report("callback available internet="
                        + c.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        + " " + info((WifiInfo) c.getTransportInfo()));
            }

            @Override
            public void onLost(Network n) {
                report("callback lost");
            }

            @Override
            public void onUnavailable() {
                report("callback unavailable");
            }
        };
        mCm.requestNetwork(new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .setNetworkSpecifier(b.build())
                .build(), mCallback);
    }

    /** What a connection to an address nobody has (TEST-NET-1) ends with. */
    private static String connect(Socket socket) {
        try (Socket s = socket) {
            s.connect(new InetSocketAddress("192.0.2.1", 9), 300);
            return "connected";
        } catch (Throwable e) {
            for (Throwable t = e; t != null; t = t.getCause()) {
                if (t instanceof ErrnoException) {
                    return OsConstants.errnoName(((ErrnoException) t).errno);
                }
            }
            return e.getClass().getSimpleName();
        }
    }

    /** Where sockets lead by both of Android's ways to a network, and without. */
    private String sockets() throws Exception {
        String out = connect(mNetwork.getSocketFactory().createSocket());
        boolean bound = mCm.bindProcessToNetwork(mNetwork);
        out += "," + bound + "," + mNetwork.equals(mCm.getBoundNetworkForProcess()) + ","
                + connect(new Socket());
        mCm.bindProcessToNetwork(null);
        return out + "," + (connect(new Socket()).equals("ENETUNREACH") ? "nowhere" : "elsewhere");
    }
}
