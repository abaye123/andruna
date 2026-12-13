package org.andruna.nsd;

import android.app.Activity;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;

import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Network service discovery through NsdManager (ADR 0212). The same
 * sources make two apps (tests/nsd-app/build.py):
 *
 * <ul>
 *   <li>{@code org.andruna.nsd}, the advertiser: checks that a bad type and
 *       a subtype registration fail, holds a multicast lock, then registers
 *       "Andruna NSD app" of type {@code _andrunansd._tcp} on port 4711 with
 *       three attributes and stays registered until it is stopped.
 *   <li>{@code org.andruna.nsd.peer}, the finder: discovers the type,
 *       resolves every service it finds (the advertiser's and one the test
 *       registers on Windows directly), follows the advertiser's with a
 *       service info callback, and reports when the advertiser's service
 *       is lost (the test stops the advertiser).
 * </ul>
 *
 * <p>Each event is logged as a warning ("nsd-app: advertiser ..." or
 * "nsd-app: peer ..."), which sysd's log
 * keeps; crates/andruna-sysd/tests/nsd_app.rs reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "NsdApp";
    static final String TYPE = "_andrunansd._tcp";
    static final String NAME = "Andruna NSD app";
    long mStart;
    NsdManager mNsd;
    final Set<String> mResolved = ConcurrentHashMap.newKeySet();
    volatile boolean mLost;

    void report(String what) {
        String role = getPackageName().endsWith(".peer") ? "peer" : "advertiser";
        Log.w(TAG, "nsd-app: " + role + " " + what + " at "
                + (SystemClock.uptimeMillis() - mStart) + " ms");
    }

    static String attributes(NsdServiceInfo s) {
        StringBuilder b = new StringBuilder();
        for (Map.Entry<String, byte[]> a : new TreeMap<>(s.getAttributes()).entrySet()) {
            if (b.length() > 0) {
                b.append(',');
            }
            b.append(a.getKey()).append(':').append(a.getValue() == null ? "null"
                    : new String(a.getValue(), StandardCharsets.UTF_8));
        }
        return b.toString();
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        mNsd = getSystemService(NsdManager.class);
        report("manager " + (mNsd != null));
        if (mNsd == null) {
            report("done");
            return;
        }
        if (getPackageName().endsWith(".peer")) {
            new Thread(this::find, "finder").start();
        } else {
            new Thread(this::advertise, "advertiser").start();
        }
    }

    // --- the advertiser ----------------------------------------------------------

    void advertise() {
        // A type Android refuses: discovery fails at once.
        mNsd.discoverServices("_x", NsdManager.PROTOCOL_DNS_SD,
                new NsdManager.DiscoveryListener() {
                    @Override
                    public void onStartDiscoveryFailed(String t, int code) {
                        report("bad type failed " + code);
                    }

                    @Override
                    public void onStopDiscoveryFailed(String t, int code) {}

                    @Override
                    public void onDiscoveryStarted(String t) {
                        report("bad type started");
                    }

                    @Override
                    public void onDiscoveryStopped(String t) {}

                    @Override
                    public void onServiceFound(NsdServiceInfo s) {}

                    @Override
                    public void onServiceLost(NsdServiceInfo s) {}
                });
        // A subtype: Windows' responder cannot advertise one.
        NsdServiceInfo sub = new NsdServiceInfo();
        sub.setServiceName("Andruna NSD sub");
        sub.setServiceType(TYPE + ",_printer");
        sub.setPort(4712);
        mNsd.registerService(sub, NsdManager.PROTOCOL_DNS_SD, new Registration("subtype"));

        WifiManager wifi = getSystemService(WifiManager.class);
        WifiManager.MulticastLock lock = wifi.createMulticastLock("nsd-app");
        lock.acquire();
        report("multicast held=" + lock.isHeld());

        NsdServiceInfo s = new NsdServiceInfo();
        s.setServiceName(NAME);
        s.setServiceType(TYPE);
        s.setPort(4711);
        s.setAttribute("path", "/nsd");
        s.setAttribute("flag", (String) null);
        s.setAttribute("heb", "שלום");
        mNsd.registerService(s, NsdManager.PROTOCOL_DNS_SD, new Registration("app"));
    }

    class Registration implements NsdManager.RegistrationListener {
        final String mWhat;

        Registration(String what) {
            mWhat = what;
        }

        @Override
        public void onServiceRegistered(NsdServiceInfo s) {
            report("registered " + mWhat + " name=" + s.getServiceName());
        }

        @Override
        public void onRegistrationFailed(NsdServiceInfo s, int code) {
            report("registration failed " + mWhat + " " + code);
        }

        @Override
        public void onServiceUnregistered(NsdServiceInfo s) {
            report("unregistered " + mWhat);
        }

        @Override
        public void onUnregistrationFailed(NsdServiceInfo s, int code) {
            report("unregistration failed " + mWhat + " " + code);
        }
    }

    // --- the finder --------------------------------------------------------------

    void find() {
        NsdManager.DiscoveryListener d = new NsdManager.DiscoveryListener() {
            @Override
            public void onStartDiscoveryFailed(String t, int code) {
                report("discovery failed " + code);
                report("done");
            }

            @Override
            public void onStopDiscoveryFailed(String t, int code) {
                report("stop failed " + code);
            }

            @Override
            public void onDiscoveryStarted(String t) {
                report("discovery started");
            }

            @Override
            public void onDiscoveryStopped(String t) {
                report("discovery stopped");
                report("done");
            }

            @Override
            public void onServiceFound(NsdServiceInfo s) {
                if (!s.getServiceName().startsWith("Andruna ")) {
                    return;
                }
                report("found name=" + s.getServiceName() + " type=" + s.getServiceType()
                        + " network=" + (s.getNetwork() != null));
                resolve(s);
                if (s.getServiceName().startsWith(NAME)) {
                    follow(s);
                }
            }

            @Override
            public void onServiceLost(NsdServiceInfo s) {
                if (!s.getServiceName().startsWith(NAME)) {
                    return;
                }
                report("lost name=" + s.getServiceName() + " type=" + s.getServiceType());
                if (!mLost) {
                    mLost = true;
                    mNsd.stopServiceDiscovery(this);
                }
            }
        };
        mNsd.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, d);
    }

    void resolve(NsdServiceInfo found) {
        mNsd.resolveService(found, new NsdManager.ResolveListener() {
            @Override
            public void onResolveFailed(NsdServiceInfo s, int code) {
                report("resolve failed name=" + s.getServiceName() + " " + code);
            }

            @Override
            public void onServiceResolved(NsdServiceInfo s) {
                InetAddress host = s.getHost();
                report("resolved name=" + s.getServiceName() + " type=" + s.getServiceType()
                        + " port=" + s.getPort() + " attrs=" + attributes(s)
                        + " addresses=" + s.getHostAddresses().size()
                        + " host=" + (host != null));
                mResolved.add(s.getServiceName());
                if (mResolved.size() >= 2) {
                    report("waiting for lost");
                }
            }
        });
    }

    void follow(NsdServiceInfo found) {
        mNsd.registerServiceInfoCallback(found, Runnable::run,
                new NsdManager.ServiceInfoCallback() {
                    @Override
                    public void onServiceInfoCallbackRegistrationFailed(int code) {
                        report("info callback failed " + code);
                    }

                    @Override
                    public void onServiceUpdated(NsdServiceInfo s) {
                        report("updated name=" + s.getServiceName() + " port=" + s.getPort());
                    }

                    @Override
                    public void onServiceLost() {
                        report("updated lost");
                    }

                    @Override
                    public void onServiceInfoCallbackUnregistered() {}
                });
    }
}
