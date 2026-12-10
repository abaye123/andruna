package org.andruna.connectivity;

import android.app.Activity;
import android.app.job.JobInfo;
import android.app.job.JobScheduler;
import android.content.BroadcastReceiver;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkInfo;
import android.net.NetworkRequest;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.net.wifi.WifiNetworkSuggestion;
import android.os.Bundle;
import android.os.Handler;
import android.util.Log;

import java.util.List;

/**
 * The connectivity test app (crates/andruna-sysd/tests/live_connectivity.rs):
 * it registers network callbacks of each kind, a CONNECTIVITY_ACTION
 * receiver and a job that needs an unmetered network, and reports what each
 * gets as "conn: <stream> <what>": stream "cb" the callbacks, "sent" the
 * broadcast, "job" the job, "state" what the queries answer, whenever that
 * changes, "wifi" what WifiManager answers, whenever that changes, and
 * "ops" what comes of trying to change Wi-Fi, once at the start.
 */
public class MainActivity extends Activity {
    static void report(String stream, String s) {
        Log.w("ConnTest", "conn: " + stream + " " + s);
    }

    private static String caps(NetworkCapabilities c) {
        StringBuilder b = new StringBuilder();
        int[] transports = {NetworkCapabilities.TRANSPORT_WIFI,
                NetworkCapabilities.TRANSPORT_ETHERNET, NetworkCapabilities.TRANSPORT_VPN};
        String[] names = {"wifi", "ethernet", "vpn"};
        for (int i = 0; i < names.length; i++) {
            if (c.hasTransport(transports[i])) {
                b.append(b.length() > 0 ? "+" : "").append(names[i]);
            }
        }
        if (c.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)) {
            b.append(" validated");
        }
        if (!c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)) {
            b.append(" metered");
        }
        return b.toString();
    }

    private class Callback extends ConnectivityManager.NetworkCallback {
        final String name;

        Callback(String name) {
            this.name = name;
        }

        private void got(String s) {
            report("cb", name + " " + s);
        }

        @Override
        public void onAvailable(Network n) {
            got("available " + n);
        }

        @Override
        public void onCapabilitiesChanged(Network n, NetworkCapabilities c) {
            got("caps " + n + " " + caps(c));
        }

        @Override
        public void onLinkPropertiesChanged(Network n, LinkProperties p) {
            got("link " + n + " " + p.getInterfaceName() + " " + p.getLinkAddresses());
        }

        @Override
        public void onLost(Network n) {
            got("lost " + n);
        }

        @Override
        public void onUnavailable() {
            got("unavailable");
        }
    }

    private ConnectivityManager mCm;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mCm = getSystemService(ConnectivityManager.class);
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent i) {
                NetworkInfo ni = i.getParcelableExtra(ConnectivityManager.EXTRA_NETWORK_INFO);
                report("sent", ni.getTypeName() + " " + ni.getState()
                        + " none=" + i.getBooleanExtra(
                                ConnectivityManager.EXTRA_NO_CONNECTIVITY, false)
                        + (isInitialStickyBroadcast() ? " sticky" : ""));
            }
        }, new IntentFilter(ConnectivityManager.CONNECTIVITY_ACTION));
        mCm.registerDefaultNetworkCallback(new Callback("default"));
        mCm.requestNetwork(new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build(),
                new Callback("wifi"));
        mCm.registerNetworkCallback(new NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build(),
                new Callback("any"));
        mCm.registerNetworkCallback(new NetworkRequest.Builder().build(),
                new Callback("once") {
                    @Override
                    public void onLinkPropertiesChanged(Network n, LinkProperties p) {
                        super.onLinkPropertiesChanged(n, p);
                        mCm.unregisterNetworkCallback(this);
                    }
                });
        mCm.requestNetwork(new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_CELLULAR).build(),
                new Callback("cellular"), 300);
        getSystemService(JobScheduler.class).schedule(
                new JobInfo.Builder(1, new ComponentName(this, NetJob.class))
                        .setRequiredNetworkType(JobInfo.NETWORK_TYPE_UNMETERED).build());
        wifiOps();
        Thread t = new Thread(this::watch, "state");
        t.setDaemon(true);
        t.start();
    }

    /** Reports what the queries answer when that changes. */
    private void watch() {
        String last = "";
        String lastWifi = "";
        while (true) {
            String wifi = wifi();
            if (!wifi.equals(lastWifi)) {
                report("wifi", wifi);
                lastWifi = wifi;
            }
            String now = state();
            if (!now.equals(last)) {
                report("state", now);
                last = now;
            }
            try {
                Thread.sleep(50);
            } catch (InterruptedException e) {
                return;
            }
        }
    }

    /** WifiManager's answers, used without a null check as apps do. */
    private String wifi() {
        WifiManager m = getApplicationContext().getSystemService(WifiManager.class);
        WifiInfo i = m.getConnectionInfo();
        int ip = i.getIpAddress();
        return "feature=" + getPackageManager().hasSystemFeature(PackageManager.FEATURE_WIFI)
                + " state=" + m.getWifiState() + " enabled=" + m.isWifiEnabled()
                + " ip=" + (ip & 0xff) + "." + (ip >> 8 & 0xff) + "." + (ip >> 16 & 0xff) + "."
                + (ip >>> 24) + " dhcp=" + (m.getDhcpInfo().ipAddress == ip)
                + " ssid=" + i.getSSID() + " bssid=" + i.getBSSID() + " id=" + i.getNetworkId()
                + " scans=" + m.getScanResults().size();
    }

    private void wifiOps() {
        WifiManager m = getApplicationContext().getSystemService(WifiManager.class);
        WifiConfiguration c = new WifiConfiguration();
        c.SSID = "\"andruna-test\"";
        List<WifiNetworkSuggestion> s = List.of(
                new WifiNetworkSuggestion.Builder().setSsid("andruna-test").build());
        report("ops", "enable=" + m.setWifiEnabled(true) + " scan=" + m.startScan()
                + " add=" + m.addNetwork(c) + " suggest=" + m.addNetworkSuggestions(s)
                + " suggested=" + m.getNetworkSuggestions().size()
                + " unsuggest=" + m.removeNetworkSuggestions(s)
                + " 5ghz=" + m.is5GHzBandSupported());
        // Without the features Android's answer is null; apps ask first.
        PackageManager pm = getPackageManager();
        report("ops", "p2p=" + getSystemService(WIFI_P2P_SERVICE) + ","
                + pm.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT)
                + " aware=" + getSystemService(WIFI_AWARE_SERVICE) + ","
                + pm.hasSystemFeature(PackageManager.FEATURE_WIFI_AWARE)
                + " rtt=" + getSystemService(WIFI_RTT_RANGING_SERVICE) + ","
                + pm.hasSystemFeature(PackageManager.FEATURE_WIFI_RTT));
        m.startLocalOnlyHotspot(new WifiManager.LocalOnlyHotspotCallback() {
            @Override
            public void onStarted(WifiManager.LocalOnlyHotspotReservation r) {
                report("ops", "hotspot started");
            }

            @Override
            public void onFailed(int reason) {
                report("ops", "hotspot failed " + reason);
            }
        }, new Handler(getMainLooper()));
    }

    private String state() {
        Network n = mCm.getActiveNetwork();
        NetworkCapabilities c = mCm.getNetworkCapabilities(n);
        LinkProperties p = mCm.getLinkProperties(n);
        NetworkInfo ni = mCm.getActiveNetworkInfo();
        // An id the service has not given.
        Network none = Network.fromNetworkHandle((65000L << 32) | 0xcafed00dL);
        String s = n + " [" + (c != null ? caps(c) : null) + "] "
                + (p != null ? p.getInterfaceName() + " " + p.getRoutes().size() : null)
                + " " + (ni != null ? ni.getTypeName() + " " + ni.getState() : null)
                + " metered=" + mCm.isActiveNetworkMetered()
                + " all=" + mCm.getAllNetworks().length
                + " bind=" + (n != null && mCm.bindProcessToNetwork(n))
                + "," + mCm.bindProcessToNetwork(none);
        mCm.bindProcessToNetwork(null);
        return s;
    }
}
