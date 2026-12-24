package org.andruna.server;

import android.content.Intent;
import android.net.ConnectionInfo;
import android.net.ConnectivityManager;
import android.net.IConnectivityManager;
import android.net.INetworkActivityListener;
import android.net.InetAddresses;
import android.net.IpPrefix;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkInfo;
import android.net.NetworkRequest;
import android.net.ProxyInfo;
import android.net.RouteInfo;
import android.net.wifi.WifiNetworkSpecifier;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Message;
import android.os.Messenger;
import android.os.Parcel;
import android.os.Parcelable;
import android.os.Process;
import android.os.RemoteException;
import android.os.ServiceSpecificException;
import android.util.Slog;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

import org.andruna.server.gen.UnsupportedIConnectivityManager;

/**
 * {@code connectivity}: the PC's network as Windows reports it to sysd, now
 * (sysd's {@code network} control line, {@link NetworkState}, ADR 0095 and
 * ADR 0188). Apps share Windows' network: there is one default network when
 * Windows has one, the one Windows routes internet traffic through, and,
 * when that is a VPN, the network that carries it. A network has the
 * transport of its adapter, INTERNET always, VALIDATED only when Windows
 * reports internet access, CAPTIVE_PORTAL when Windows reports a sign-in
 * page, NOT_METERED and NOT_ROAMING as Windows' connection cost says. The
 * proxy is Windows' (sysd's {@code proxy} line, ADR 0148): a direct proxy
 * with its exclusion list, or a PAC proxy that {@link ProxyService}
 * resolves. An app the user tied to an adapter has that adapter's network
 * only, and one with a proxy of its own has that ({@link Control.AppNetwork},
 * ADR 0250); requestNetwork finds also a network that is not the default
 * one.
 *
 * <p>Changes reach the registered callbacks and CONNECTIVITY_ACTION's
 * receivers in Android's order ({@link NetworkCallbacks}), on one thread,
 * as from Android's ConnectivityService; the queries answer the state the
 * callbacks were told, or are being told. A callback is kept until it is
 * released or its app's binder dies. CONNECTIVITY_ACTION is sticky and
 * reaches manifest receivers only of apps that target API 23 or lower.
 *
 * <p>A request with a {@link WifiNetworkSpecifier} gets a device's own
 * Wi-Fi network, for that app alone ({@link WifiRequests}, ADR 0267). A
 * Wi-Fi network's capabilities carry its {@code WifiInfo}, with the name
 * only for a callback that asks for it and an app that may know it.
 *
 * <p>Implemented: getActiveNetwork, getActiveNetworkForUid,
 * getActiveNetworkInfo, getActiveNetworkInfoForUid, getNetworkInfo,
 * getNetworkInfoForUid, getAllNetworkInfo, getNetworkForType,
 * getAllNetworks, isNetworkSupported, getNetworkCapabilities,
 * getLinkProperties, getLinkPropertiesForType, getActiveLinkProperties,
 * isActiveNetworkMetered, getRestrictBackgroundStatusByCaller (no Data
 * Saver), getProxyForNetwork, getGlobalProxy,
 * getEnabledConnectivityManagerFeatures (none), requestNetwork (with its
 * timeout), listenForNetwork, releaseNetworkRequest. Every other method,
 * callbacks by PendingIntent included: Android's unsupported path.
 */
public final class ConnectivityService extends UnsupportedIConnectivityManager {
    public static final String NAME = "connectivity";
    private static final String TAG = "AndrunaConnectivity";
    /** Android's limit of requests per uid. */
    private static final int MAX_REQUESTS_PER_UID = 100;

    /** A registered callback. */
    private final class Registered implements IBinder.DeathRecipient {
        final NetworkRequest request;
        final int uid;
        /** The app's package; null for the system. */
        final String packageName;
        final Messenger messenger;
        final IBinder binder;
        /** NetworkCallback's flags. */
        final int flags;
        /** A request for a device's Wi-Fi network; else null. */
        volatile WifiRequests.Request wifi;

        Registered(NetworkRequest request, int uid, String packageName, Messenger messenger,
                IBinder binder, int flags) {
            this.flags = flags;
            this.request = request;
            this.uid = uid;
            this.packageName = packageName;
            this.messenger = messenger;
            this.binder = binder;
        }

        @Override
        public void binderDied() {
            if (release(this)) {
                Slog.i(TAG, "network callback " + request.requestId + " of uid " + uid
                        + " removed: its process ended");
            }
        }
    }

    private final Control mControl;
    private final WifiInfos mWifiInfos;
    private final WifiRequests mWifi;
    /** The importance of a process ({@code ActivityManager}); null before it is known. */
    private volatile java.util.function.IntUnaryOperator mImportance;
    private final Coverage mCoverage;
    private final Handler mHandler;
    /** The registered callbacks by request id. */
    private final Map<Integer, Registered> mRequests = new HashMap<>();
    private int mNextRequestId = 1;
    /** What the callbacks know; used on {@link #mHandler}'s thread only. */
    private final NetworkCallbacks<Registered> mCallbacks;
    private volatile List<NetworkState> mNetworks = Collections.emptyList();
    /** The PC's networks that are not the default one (ADR 0250). */
    private volatile List<NetworkState> mOthers = Collections.emptyList();
    /** On {@link #mHandler}'s thread only, as {@link #mPending}. */
    private Consumer<Intent> mBroadcaster;
    /** Networks reported before the activity manager exists. */
    private List<NetworkState> mPending;
    private List<NetworkState> mPendingOthers;

    ConnectivityService(Control control, WifiInfos wifiInfos, WifiRequests wifi) {
        mControl = control;
        mWifiInfos = wifiInfos;
        mWifi = wifi;
        control.setJoinedListener(wifi::onNetwork);
        mCoverage = new Coverage(NAME, getClass(), IConnectivityManager.Stub.class);
        mCallbacks = new NetworkCallbacks<>(
                (r, n) -> r.request.networkCapabilities.satisfiedByNetworkCapabilities(
                        capabilities(n)),
                new NetworkCallbacks.Sink<Registered>() {
                    @Override
                    public void callback(Registered r, NetworkCallbacks.What what,
                            NetworkState network) {
                        send(r, what, network);
                    }

                    @Override
                    public void legacy(NetworkState network, boolean connected, boolean none) {
                        sendLegacyBroadcast(network, connected, none);
                    }
                },
                (r, networks, others) -> control.viewOf(r.packageName, networks, others));
        HandlerThread t = new HandlerThread("andruna-connectivity");
        t.start();
        mHandler = new Handler(t.getLooper());
        // Each list is taken, in order: a network that is being replaced
        // is in one of them only.
        control.addNetworkListener(n -> {
            List<NetworkState> others = control.otherNetworks();
            mHandler.post(() -> update(n, others));
        });
    }

    void setImportance(java.util.function.IntUnaryOperator ofPid) {
        mImportance = ofPid;
    }

    /** The package of an app's uid; null for the system. */
    private String packageOf(int uid) {
        if (uid < Process.FIRST_APPLICATION_UID) {
            return null;
        }
        List<Control.Pkg> p = mControl.packagesForUid(uid);
        return p.isEmpty() ? null : p.get(0).name;
    }

    private String caller() {
        return packageOf(Binder.getCallingUid());
    }

    /** The networks of a package, the default one first (ADR 0250). */
    private List<NetworkState> networksOf(String packageName) {
        return mControl.viewOf(packageName, mNetworks, mOthers);
    }

    /**
     * The user chose another adapter or proxy for {@code packageName}
     * (ADR 0250).
     */
    public void appChanged(String packageName, boolean proxy) {
        mHandler.post(() -> {
            // The same networks: only that app's requests see others.
            mCallbacks.update(mNetworks, mOthers);
            if (proxy) {
                mCallbacks.linkChanged(r -> packageName.equals(r.packageName));
            }
        });
    }

    /** Who sends CONNECTIVITY_ACTION (the activity manager). */
    public void setBroadcaster(Consumer<Intent> broadcaster) {
        mHandler.post(() -> {
            mBroadcaster = broadcaster;
            if (mPending != null) {
                update(mPending, mPendingOthers);
                mPending = null;
            }
        });
    }

    /** Windows' proxy changed: it is part of every network's link properties. */
    public void proxyChanged() {
        mHandler.post(() -> mCallbacks.linkChanged(r -> true));
    }

    private void update(List<NetworkState> now, List<NetworkState> others) {
        if (mBroadcaster == null) {
            mPending = now;
            mPendingOthers = others;
            return;
        }
        Slog.i(TAG, "networks " + now + ", others " + others + ", " + mCallbacks.size()
                + " callback(s)");
        mNetworks = now;
        mOthers = others;
        mCallbacks.update(now, others);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** The network apps' traffic uses, a VPN included; null without one. */
    private NetworkState active() {
        return activeOf(caller());
    }

    private NetworkState activeOf(String packageName) {
        List<NetworkState> n = networksOf(packageName);
        return n.isEmpty() ? null : n.get(0);
    }

    private NetworkState byId(Network network) {
        if (network != null) {
            for (NetworkState n : mNetworks) {
                if (n.id == network.getNetId()) {
                    return n;
                }
            }
            for (NetworkState n : mOthers) {
                if (n.id == network.getNetId()) {
                    return n;
                }
            }
            // One joined for an app is nobody else's.
            NetworkState own = mWifi.networkOf(caller());
            if (own != null && own.id == network.getNetId()) {
                return own;
            }
        }
        return null;
    }

    /** The network's legacy type; TYPE_NONE for a transport without one. */
    private static int legacyType(NetworkState n) {
        if (n.isVpn()) {
            return ConnectivityManager.TYPE_VPN;
        }
        switch (n.transports.isEmpty() ? "" : n.transports.get(0)) {
            case "wifi":
                return ConnectivityManager.TYPE_WIFI;
            case "ethernet":
                return ConnectivityManager.TYPE_ETHERNET;
            case "cellular":
                return ConnectivityManager.TYPE_MOBILE;
            case "bluetooth":
                return ConnectivityManager.TYPE_BLUETOOTH;
            default:
                return ConnectivityManager.TYPE_NONE;
        }
    }

    /** The legacy API's network of {@code type}: the default one or a VPN. */
    private NetworkState byLegacyType(int type) {
        List<NetworkState> networks = networksOf(caller());
        NetworkState system = NetworkCallbacks.systemDefault(networks);
        for (NetworkState n : networks) {
            if ((n == system || n.isVpn()) && type != ConnectivityManager.TYPE_NONE
                    && legacyType(n) == type) {
                return n;
            }
        }
        return null;
    }

    private static NetworkInfo info(int type, boolean connected, boolean roaming) {
        NetworkInfo ni = new NetworkInfo(type, 0, ConnectivityManager.getNetworkTypeName(type), "");
        ni.setDetailedState(connected ? NetworkInfo.DetailedState.CONNECTED
                : NetworkInfo.DetailedState.DISCONNECTED, null, null);
        ni.setIsAvailable(true);
        ni.setRoaming(roaming);
        return ni;
    }

    private static NetworkInfo info(NetworkState n) {
        return info(legacyType(n), true, n.roaming);
    }

    /**
     * The ConnectivityManager features the service turns on: none. They
     * are optimizations of Android's own connectivity service
     * (FEATURE_USE_DECLARED_METHODS_FOR_CALLBACKS,
     * FEATURE_QUEUE_NETWORK_AGENT_EVENTS_IN_SYSTEM_SERVER) and network
     * slicing, which this service does not do; with none, the manager
     * keeps its default behavior.
     */
    @Override
    public long getEnabledConnectivityManagerFeatures() {
        return 0L;
    }

    @Override
    public Network getActiveNetwork() {
        NetworkState n = active();
        return n != null ? new Network(n.id) : null;
    }

    @Override
    public Network getActiveNetworkForUid(int uid, boolean ignoreBlocked) {
        NetworkState n = activeOf(packageOf(uid));
        return n != null ? new Network(n.id) : null;
    }

    @Override
    public NetworkInfo getActiveNetworkInfo() {
        // Below a VPN the network that carries it, as on Android.
        NetworkState n = NetworkCallbacks.systemDefault(networksOf(caller()));
        return n != null ? info(n) : null;
    }

    @Override
    public NetworkInfo getActiveNetworkInfoForUid(int uid, boolean ignoreBlocked) {
        NetworkState n = NetworkCallbacks.systemDefault(networksOf(packageOf(uid)));
        return n != null ? info(n) : null;
    }

    @Override
    public NetworkInfo getNetworkInfo(int networkType) {
        if (!isNetworkSupported(networkType)) {
            return null;
        }
        NetworkState n = byLegacyType(networkType);
        return n != null ? info(n) : info(networkType, false, false);
    }

    @Override
    public NetworkInfo getNetworkInfoForUid(Network network, int uid, boolean ignoreBlocked) {
        NetworkState n = byId(network);
        return n != null ? info(n) : null;
    }

    @Override
    public NetworkInfo[] getAllNetworkInfo() {
        List<NetworkInfo> all = new ArrayList<>();
        for (int type = 0; type <= ConnectivityManager.MAX_NETWORK_TYPE; type++) {
            NetworkInfo ni = getNetworkInfo(type);
            if (ni != null) {
                all.add(ni);
            }
        }
        return all.toArray(new NetworkInfo[0]);
    }

    @Override
    public Network getNetworkForType(int networkType) {
        NetworkState n = byLegacyType(networkType);
        return n != null ? new Network(n.id) : null;
    }

    @Override
    public Network[] getAllNetworks() {
        String app = caller();
        java.util.Set<Integer> ids = new java.util.LinkedHashSet<>();
        for (NetworkState n : networksOf(app)) {
            ids.add(n.id);
        }
        // Another network is up for the app that asked for it, as Android
        // brings up the cellular one beside Wi-Fi.
        if (app != null) {
            for (int id : mCallbacks.requested(r -> app.equals(r.packageName))) {
                for (NetworkState n : mOthers) {
                    if (n.id == id) {
                        ids.add(id);
                    }
                }
            }
        }
        NetworkState own = mWifi.networkOf(app);
        if (own != null) {
            ids.add(own.id);
        }
        Network[] out = new Network[ids.size()];
        int i = 0;
        for (int id : ids) {
            out[i++] = new Network(id);
        }
        return out;
    }

    @Override
    public boolean isNetworkSupported(int networkType) {
        return networkType == ConnectivityManager.TYPE_WIFI
                || networkType == ConnectivityManager.TYPE_ETHERNET
                || networkType == ConnectivityManager.TYPE_VPN
                || byLegacyType(networkType) != null;
    }

    /** The network's capabilities, only as Windows reports them. */
    static NetworkCapabilities capabilities(NetworkState n) {
        NetworkCapabilities.Builder b = new NetworkCapabilities.Builder();
        for (String t : n.transports) {
            switch (t) {
                case "wifi":
                    b.addTransportType(NetworkCapabilities.TRANSPORT_WIFI);
                    break;
                case "ethernet":
                    b.addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET);
                    break;
                case "cellular":
                    b.addTransportType(NetworkCapabilities.TRANSPORT_CELLULAR);
                    break;
                case "bluetooth":
                    b.addTransportType(NetworkCapabilities.TRANSPORT_BLUETOOTH);
                    break;
                case "vpn":
                    b.addTransportType(NetworkCapabilities.TRANSPORT_VPN);
                    b.removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN);
                    break;
                default:
                    break;
            }
        }
        b.addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
        b.addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_SUSPENDED);
        b.addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_CONGESTED);
        b.addCapability(NetworkCapabilities.NET_CAPABILITY_FOREGROUND);
        // Requests that name no unusual capability ask for it
        // (NetworkRequest.Builder); only a carrier's network lacks it.
        b.addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VCN_MANAGED);
        if (n.validated()) {
            b.addCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED);
        } else if (n.level.equals("captive")) {
            b.addCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL);
        }
        if (!n.metered) {
            b.addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED);
        }
        if (!n.roaming) {
            b.addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING);
        }
        return b.build();
    }

    @Override
    public NetworkCapabilities getNetworkCapabilities(Network network, String callingPackageName,
            String callingAttributionTag) {
        NetworkState n = byId(network);
        int uid = Binder.getCallingUid();
        // As Android's: without what tells the location.
        return n != null ? capabilities(n, uid, packageOf(uid), false) : null;
    }

    /** The capabilities an app gets, with a Wi-Fi network's WifiInfo. */
    private NetworkCapabilities capabilities(NetworkState n, int uid, String packageName,
            boolean location) {
        NetworkCapabilities c = capabilities(n);
        if (n.transports.size() != 1 || !n.transports.get(0).equals("wifi")) {
            return c;
        }
        NetworkCapabilities.Builder b = new NetworkCapabilities.Builder(c)
                .setTransportInfo(mWifiInfos.of(uid, packageName, n, location));
        NetworkState own = mWifi.networkOf(packageName);
        if (own != null && own.id == n.id) {
            // A device's own network: no app takes it for the internet.
            b.removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
            b.removeCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED);
            b.removeCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL);
        }
        return b.build();
    }

    /** The network's addresses, routes and DNS servers, with Windows' proxy. */
    private LinkProperties linkProperties(NetworkState n, String packageName) {
        LinkProperties lp = new LinkProperties();
        lp.setInterfaceName(n.iface);
        lp.setMtu(n.mtu);
        lp.setDomains(n.domain);
        boolean v4 = false;
        boolean v6 = false;
        for (String a : n.addresses) {
            int slash = a.lastIndexOf('/');
            InetAddress ip = InetAddresses.parseNumericAddress(a.substring(0, slash));
            int prefix = Integer.parseInt(a.substring(slash + 1));
            lp.addLinkAddress(new LinkAddress(ip, prefix));
            lp.addRoute(new RouteInfo(new IpPrefix(ip, prefix), null, n.iface,
                    RouteInfo.RTN_UNICAST));
            v4 |= ip instanceof Inet4Address;
            v6 |= !(ip instanceof Inet4Address) && !ip.isLinkLocalAddress();
        }
        for (String g : n.gateways) {
            addDefaultRoute(lp, g);
        }
        if (n.gateways.isEmpty()) {
            // The link is the default route itself.
            if (v4) {
                addDefaultRoute(lp, "0.0.0.0");
            }
            if (v6) {
                addDefaultRoute(lp, "::");
            }
        }
        for (String d : n.dns) {
            lp.addDnsServer(InetAddresses.parseNumericAddress(d));
        }
        lp.setHttpProxy(proxyInfo(mControl.proxyOf(packageName)));
        return lp;
    }

    /** A default route through {@code gateway} (the any address: none). */
    private static void addDefaultRoute(LinkProperties lp, String gateway) {
        InetAddress g = InetAddresses.parseNumericAddress(gateway);
        InetAddress any = InetAddresses.parseNumericAddress(
                g instanceof Inet4Address ? "0.0.0.0" : "::");
        lp.addRoute(new RouteInfo(new IpPrefix(any, 0), g, lp.getInterfaceName(),
                RouteInfo.RTN_UNICAST));
    }

    @Override
    public LinkProperties getLinkProperties(Network network) {
        NetworkState n = byId(network);
        return n != null ? linkProperties(n, caller()) : null;
    }

    @Override
    public LinkProperties getLinkPropertiesForType(int networkType) {
        NetworkState n = byLegacyType(networkType);
        return n != null ? linkProperties(n, caller()) : null;
    }

    @Override
    public LinkProperties getActiveLinkProperties() {
        String app = caller();
        NetworkState n = NetworkCallbacks.systemDefault(networksOf(app));
        return n != null ? linkProperties(n, app) : null;
    }

    @Override
    public NetworkRequest requestNetwork(int asUid, NetworkCapabilities need, int reqType,
            Messenger messenger, int timeoutMs, IBinder binder, int legacyType, int callbackFlags,
            String callingPackageName, String callingAttributionTag, int declaredMethodsFlag) {
        NetworkRequest.Type[] types = NetworkRequest.Type.values();
        if (reqType < 0 || reqType >= types.length) {
            throw new IllegalArgumentException("Unsupported request type " + reqType);
        }
        if (timeoutMs < 0) {
            throw new IllegalArgumentException("Bad timeout specified");
        }
        NetworkCapabilities caps;
        NetworkCallbacks.Kind kind;
        switch (types[reqType]) {
            case TRACK_DEFAULT:
            case TRACK_SYSTEM_DEFAULT:
                // The app names none: the default network's, a VPN's too.
                caps = new NetworkCapabilities.Builder()
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VCN_MANAGED)
                        .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                        .build();
                kind = types[reqType] == NetworkRequest.Type.TRACK_DEFAULT
                        ? NetworkCallbacks.Kind.DEFAULT : NetworkCallbacks.Kind.SYSTEM_DEFAULT;
                break;
            case LISTEN:
                throw new IllegalArgumentException("Unsupported request type LISTEN");
            default:
                caps = new NetworkCapabilities(need);
                kind = NetworkCallbacks.Kind.REQUEST;
                break;
        }
        // With the internet it asks for what no device's network has, and
        // waits, as on Android.
        if (kind == NetworkCallbacks.Kind.REQUEST
                && caps.getNetworkSpecifier() instanceof WifiNetworkSpecifier
                && !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
            return requestWifi(caps, types[reqType], legacyType, messenger, binder, timeoutMs,
                    callbackFlags);
        }
        return register(caps, types[reqType], kind, legacyType, messenger, binder, timeoutMs,
                callbackFlags);
    }

    /** A request for a device's own Wi-Fi network (ADR 0267). */
    private NetworkRequest requestWifi(NetworkCapabilities caps, NetworkRequest.Type type,
            int legacyType, Messenger messenger, IBinder binder, int timeoutMs, int flags) {
        int uid = Binder.getCallingUid();
        if (Permissions.check(android.Manifest.permission.CHANGE_NETWORK_STATE, uid)
                != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("ConnectivityService: uid " + uid
                    + " does not have android.permission.CHANGE_NETWORK_STATE.");
        }
        BrokerCodec.Caller caller = Broker.caller(mControl, null);
        java.util.function.IntUnaryOperator importance = mImportance;
        boolean seen = importance != null && importance.applyAsInt(caller.pid)
                <= android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE;
        WifiNetworkSpecifier specifier = (WifiNetworkSpecifier) caps.getNetworkSpecifier();
        Registered r = newRequest(caps, type, legacyType, messenger, binder, flags);
        if (!linked(r)) {
            return r.request;
        }
        if (!seen) {
            // Android refuses an app the user does not see.
            Slog.i(TAG, "Wi-Fi request of uid " + uid + " refused: not in the foreground");
            mHandler.post(() -> timedOut(r));
            return r.request;
        }
        if (timeoutMs > 0) {
            mHandler.postDelayed(() -> timedOut(r), r, timeoutMs);
        }
        WifiRequests.Request w = mWifi.start(caller, specifier, new WifiRequests.Sink() {
            @Override
            public void available(NetworkState n) {
                mHandler.post(() -> send(r, NetworkCallbacks.What.AVAILABLE, n));
            }

            @Override
            public void changed(NetworkState before, NetworkState now) {
                mHandler.post(() -> {
                    if (!before.sameCapabilities(now)) {
                        send(r, NetworkCallbacks.What.CAPABILITIES, now);
                    }
                    if (!before.sameLink(now)) {
                        send(r, NetworkCallbacks.What.LINK, now);
                    }
                });
            }

            @Override
            public void lost(NetworkState n) {
                mHandler.post(() -> send(r, NetworkCallbacks.What.LOST, n));
            }

            @Override
            public void unavailable() {
                mHandler.post(() -> timedOut(r));
            }
        });
        r.wifi = w;
        if (!registered(r)) {
            // Released meanwhile, before it was known here.
            mWifi.release(w);
        }
        return r.request;
    }

    @Override
    public NetworkRequest listenForNetwork(NetworkCapabilities need, Messenger messenger,
            IBinder binder, int callbackFlags, String callingPackageName,
            String callingAttributionTag, int declaredMethodsFlag) {
        return register(new NetworkCapabilities(need), NetworkRequest.Type.LISTEN,
                NetworkCallbacks.Kind.LISTEN, ConnectivityManager.TYPE_NONE, messenger, binder, 0,
                callbackFlags);
    }

    @Override
    public void releaseNetworkRequest(NetworkRequest request) {
        if (request == null) {
            throw new NullPointerException("request");
        }
        int uid = Binder.getCallingUid();
        Registered r;
        synchronized (mRequests) {
            r = mRequests.get(request.requestId);
        }
        if (r == null) {
            return;
        }
        if (r.uid != uid && uid != Process.SYSTEM_UID) {
            Slog.w(TAG, "uid " + uid + " tried to release a request of uid " + r.uid);
            return;
        }
        release(r);
    }

    /** Forgets a callback; false when that was done before. */
    private boolean release(Registered r) {
        synchronized (mRequests) {
            if (!mRequests.remove(r.request.requestId, r)) {
                return false;
            }
        }
        if (r.binder != null) {
            try {
                r.binder.unlinkToDeath(r, 0);
            } catch (java.util.NoSuchElementException e) {
                // It died before it was linked.
            }
        }
        WifiRequests.Request w = r.wifi;
        if (w != null) {
            mWifi.release(w);
        }
        mHandler.removeCallbacksAndMessages(r);
        mHandler.post(() -> mCallbacks.remove(r));
        return true;
    }

    private boolean registered(Registered r) {
        synchronized (mRequests) {
            return mRequests.get(r.request.requestId) == r;
        }
    }

    private Registered newRequest(NetworkCapabilities caps, NetworkRequest.Type type,
            int legacyType, Messenger messenger, IBinder binder, int flags) {
        int uid = Binder.getCallingUid();
        String packageName = packageOf(uid);
        synchronized (mRequests) {
            int own = 0;
            for (Registered o : mRequests.values()) {
                own += o.uid == uid ? 1 : 0;
            }
            if (own >= MAX_REQUESTS_PER_UID && uid != Process.SYSTEM_UID) {
                throw new ServiceSpecificException(ConnectivityManager.Errors.TOO_MANY_REQUESTS);
            }
            int id = mNextRequestId++;
            Registered r = new Registered(new NetworkRequest(caps, legacyType, id, type), uid,
                    packageName, messenger, binder, flags);
            mRequests.put(id, r);
            return r;
        }
    }

    /** Whether the app is still there; its request ends with it. */
    private static boolean linked(Registered r) {
        if (r.binder != null) {
            try {
                r.binder.linkToDeath(r, 0);
            } catch (RemoteException e) {
                r.binderDied();
                return false;
            }
        }
        return true;
    }

    private NetworkRequest register(NetworkCapabilities caps, NetworkRequest.Type type,
            NetworkCallbacks.Kind kind, int legacyType, Messenger messenger, IBinder binder,
            int timeoutMs, int flags) {
        Registered r = newRequest(caps, type, legacyType, messenger, binder, flags);
        if (!linked(r)) {
            return r.request;
        }
        mHandler.post(() -> {
            if (!registered(r)) {
                return;
            }
            mCallbacks.add(r, kind);
            if (timeoutMs > 0 && !mCallbacks.satisfied(r)) {
                mHandler.postDelayed(() -> timedOut(r), r, timeoutMs);
            }
        });
        return r.request;
    }

    /** requestNetwork's timeout: no network came, and the request ends. */
    private void timedOut(Registered r) {
        if (registered(r)) {
            sendMessage(r, ConnectivityManager.CALLBACK_UNAVAIL, new Bundle());
            release(r);
        }
    }

    private static void put(Bundle b, Parcelable p) {
        b.putParcelable(p.getClass().getSimpleName(), p);
    }

    private NetworkCapabilities capabilities(Registered r, NetworkState n) {
        return capabilities(n, r.uid, r.packageName,
                (r.flags & ConnectivityManager.NetworkCallback.FLAG_INCLUDE_LOCATION_INFO) != 0);
    }

    /** Sends a callback as ConnectivityManager's CallbackHandler reads it. */
    private void send(Registered r, NetworkCallbacks.What what, NetworkState n) {
        if (!registered(r)) {
            return;
        }
        Bundle b = new Bundle();
        put(b, new Network(n.id));
        switch (what) {
            case AVAILABLE:
                // The request's timeout no longer runs.
                mHandler.removeCallbacksAndMessages(r);
                put(b, capabilities(r, n));
                put(b, linkProperties(n, r.packageName));
                sendMessage(r, ConnectivityManager.CALLBACK_AVAILABLE, b);
                break;
            case LOST:
                sendMessage(r, ConnectivityManager.CALLBACK_LOST, b);
                break;
            case CAPABILITIES:
                put(b, capabilities(r, n));
                sendMessage(r, ConnectivityManager.CALLBACK_CAP_CHANGED, b);
                break;
            case LINK:
                put(b, linkProperties(n, r.packageName));
                sendMessage(r, ConnectivityManager.CALLBACK_IP_CHANGED, b);
                break;
        }
    }

    private void sendMessage(Registered r, int what, Bundle b) {
        if (r.messenger == null) {
            return;
        }
        put(b, r.request);
        Message m = Message.obtain();
        m.what = what;
        m.arg1 = 0; // not blocked
        m.setData(b);
        try {
            r.messenger.send(m);
        } catch (RemoteException e) {
            // The death recipient removes it.
            Slog.w(TAG, "the app is gone before its callback: " + e);
        }
    }

    /**
     * CONNECTIVITY_ACTION as {@code sendLegacyNetworkBroadcast} makes it,
     * for the types Android tracks.
     */
    private void sendLegacyBroadcast(NetworkState n, boolean connected, boolean none) {
        int type = legacyType(n);
        if (type == ConnectivityManager.TYPE_NONE) {
            return;
        }
        Intent i = new Intent(ConnectivityManager.CONNECTIVITY_ACTION);
        i.putExtra(ConnectivityManager.EXTRA_NETWORK_INFO, info(type, connected, n.roaming));
        i.putExtra(ConnectivityManager.EXTRA_NETWORK_TYPE, type);
        if (none) {
            i.putExtra(ConnectivityManager.EXTRA_NO_CONNECTIVITY, true);
        }
        NetworkState system = NetworkCallbacks.systemDefault(mNetworks);
        i.putExtra(ConnectivityManager.EXTRA_INET_CONDITION,
                !none && system != null && system.validated() ? 100 : 0);
        mBroadcaster.accept(i);
    }

    @Override
    public boolean isActiveNetworkMetered() {
        NetworkState n = active();
        // No network: Android answers true (treat as metered).
        return n == null || n.metered;
    }

    /** There is no Data Saver to turn on: no app's background data is restricted. */
    @Override
    public int getRestrictBackgroundStatusByCaller() {
        return android.net.ConnectivityManager.RESTRICT_BACKGROUND_STATUS_DISABLED;
    }

    /** Android's ProxyInfo for sysd's proxy line; null for none. */
    static ProxyInfo proxyInfo(Control.ProxySpec p) {
        if (p == null) {
            return null;
        }
        if (p.pac != null) {
            return ProxyInfo.buildPacProxy(android.net.Uri.parse(p.pac));
        }
        if (p.host != null && p.port > 0) {
            return ProxyInfo.buildDirectProxy(p.host, p.port, java.util.Arrays.asList(p.exclusions));
        }
        return null;
    }

    @Override
    public ProxyInfo getProxyForNetwork(Network network) {
        // Every network's (and the global) proxy: the app's own, or Windows'.
        if (network != null && byId(network) == null) {
            return null;
        }
        return proxyInfo(mControl.proxyOf(caller()));
    }

    @Override
    public ProxyInfo getGlobalProxy() {
        return proxyInfo(mControl.proxyOf(caller()));
    }

    /**
     * Android answers false while the radio of the network sleeps to save
     * power, for an app to wait with work that can wait. The PC's adapters
     * have no such state to report: always active, as on Android for a
     * network whose activity is not tracked.
     */
    @Override
    public boolean isDefaultNetworkActive() {
        return true;
    }

    /** The network is always active, so it never becomes active. */
    @Override
    public void registerNetworkActivityListener(INetworkActivityListener l) {}

    @Override
    public void unregisterNetworkActivityListener(INetworkActivityListener l) {}

    /** Android tells the owner of a connection only to a VPN app it goes through; there is none. */
    @Override
    public int getConnectionOwnerUid(ConnectionInfo connectionInfo) {
        return Process.INVALID_UID;
    }

    /** Android's: no limit on a network that is not metered, else its default configuration. */
    @Override
    public int getMultipathPreference(Network network) {
        NetworkState n = byId(network);
        return n != null && !n.metered ? ConnectivityManager.MULTIPATH_PREFERENCE_UNMETERED : 0;
    }
}
