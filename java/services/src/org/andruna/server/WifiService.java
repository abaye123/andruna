package org.andruna.server;

import android.content.Intent;
import android.net.ConnectivityManager;
import android.net.DhcpInfo;
import android.net.NetworkInfo;
import android.net.wifi.ILocalOnlyHotspotCallback;
import android.net.wifi.IScanResultsCallback;
import android.net.wifi.IWifiManager;
import android.net.wifi.ScanResult;
import android.net.wifi.SoftApConfiguration;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.net.wifi.WifiNetworkSuggestion;
import android.net.wifi.WifiSsid;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteCallbackList;
import android.os.RemoteException;
import android.os.SystemClock;
import android.os.WorkSource;

import com.android.modules.utils.ParceledListSlice;

import org.andruna.server.gen.UnsupportedIWifiManager;

import java.net.InetAddress;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;

/**
 * {@code wifi} (ADR 0124, ADR 0267): the PC's Wi-Fi through Windows, by way
 * of sysd ({@link WifiLink}, and the {@code wifi} control line).
 *
 * <ul>
 *   <li>State: enabled or disabled as the radio is; disabled without an
 *       adapter. WIFI_STATE_CHANGED and NETWORK_STATE_CHANGED tell of a
 *       change.
 *   <li>Connection info: the network's name, access point and signal for an
 *       app with location access (by target SDK, {@link WifiRules}), else
 *       redacted as Android does ({@link WifiInfos}).
 *   <li>Scans: startScan (4 in 2 minutes for each app) and getScanResults
 *       for the same apps; for others false and an empty list. Targeting
 *       API 33 changes nothing here: NEARBY_WIFI_DEVICES does not stand in
 *       for location in these calls on Android either.
 *   <li>Networks: an app that targets API 28 or lower adds, joins and
 *       leaves networks of its own ({@link WifiNetworks}); it sees the
 *       PC's network as number 0 and no other of the user's. For later
 *       targets these calls fail as on Android.
 *   <li>Suggestions: kept while the system server runs, joined when the PC
 *       is on no Wi-Fi network and the user agrees.
 *   <li>Hotspot: off; a local-only hotspot fails (ERROR_GENERIC).
 *   <li>Wi-Fi locks: accepted and tracked per token until released or the
 *       holder dies; Windows keeps the adapter's power state.
 *   <li>Multicast locks (ADR 0212): accepted and tracked the same way. A
 *       PC's network adapters do not filter multicast as a phone's Wi-Fi
 *       does to save power, so multicast reaches apps with or without a
 *       lock.
 *   <li>Signal levels: Android's scale, 0 to 4, for any strength an app
 *       asks about.
 *   <li>Bands: 2.4 GHz, as Android's own default says; Andruna does not
 *       ask Windows which others the adapter has, and reports none.
 *   <li>setWifiEnabled: false (apps targeting Q and later get false on
 *       Android too; Windows owns the radio).
 * </ul>
 *
 * <p>Permissions as Android's: ACCESS_WIFI_STATE to read the state, the
 * connection, scan results and networks; CHANGE_WIFI_STATE to scan, add,
 * join and suggest; WAKE_LOCK for Wi-Fi locks; CHANGE_WIFI_MULTICAST_STATE
 * for multicast locks (SecurityException otherwise).
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class WifiService extends UnsupportedIWifiManager {
    public static final String NAME = "wifi";

    private final Control mControl;
    private final Coverage mCoverage;
    private final Map<IBinder, IBinder.DeathRecipient> mLocks = new HashMap<>();
    private final Map<IBinder, IBinder.DeathRecipient> mMulticastLocks = new HashMap<>();

    private final WifiLink mLink;
    private final WifiInfos mInfos;
    private final WifiRequests mRequests;
    private final WifiNetworks mNetworks;
    private final RemoteCallbackList<IScanResultsCallback> mScanCallbacks =
            new RemoteCallbackList<>();
    private volatile Consumer<Intent> mBroadcaster;
    /** What the last broadcasts said; on the link's thread. */
    private int mToldState = WifiManager.WIFI_STATE_UNKNOWN;
    private Boolean mToldConnected;

    WifiService(Control control, WifiLink link, WifiInfos infos, WifiRequests requests) {
        mControl = control;
        mLink = link;
        mInfos = infos;
        mRequests = requests;
        mNetworks = new WifiNetworks(link, () -> wifi().link.equals("connected"),
                infos::mayKnowNetworks);
        mCoverage = new Coverage(NAME, getClass(), IWifiManager.Stub.class);
        link.addListener(new WifiLink.Listener() {
            @Override
            public void scanned(boolean ok) {
                tellScanned(ok);
            }

            @Override
            public void changed() {
                tellState();
            }
        });
        control.addNetworkListener(n -> link.handler().post(this::tellConnected));
        // This line comes after Windows' own notice, or before it.
        control.setWifiListener(() -> link.handler().post(() -> {
            tellState();
            mNetworks.changed();
        }));
    }

    /**
     * Who sends the Wi-Fi broadcasts; {@code sticky} the ones a later
     * receiver gets too.
     */
    void setBroadcaster(Consumer<Intent> broadcaster, Consumer<Intent> sticky) {
        mNetworks.setBroadcaster(broadcaster);
        mLink.handler().post(() -> {
            mBroadcaster = broadcaster;
            mSticky = sticky;
            tellState();
            tellConnected();
        });
    }

    private Consumer<Intent> mSticky;

    private void tellState() {
        int now = state();
        if (mSticky == null || now == mToldState) {
            return;
        }
        Intent i = new Intent(WifiManager.WIFI_STATE_CHANGED_ACTION);
        i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT);
        i.putExtra(WifiManager.EXTRA_WIFI_STATE, now);
        i.putExtra(WifiManager.EXTRA_PREVIOUS_WIFI_STATE, mToldState);
        mToldState = now;
        mSticky.accept(i);
    }

    private void tellConnected() {
        boolean now = pcs() != null;
        if (mSticky == null || (mToldConnected != null && mToldConnected == now)) {
            return;
        }
        mToldConnected = now;
        NetworkInfo ni = new NetworkInfo(ConnectivityManager.TYPE_WIFI, 0, "WIFI", "");
        ni.setDetailedState(now ? NetworkInfo.DetailedState.CONNECTED
                : NetworkInfo.DetailedState.DISCONNECTED, null, null);
        ni.setIsAvailable(true);
        Intent i = new Intent(WifiManager.NETWORK_STATE_CHANGED_ACTION);
        i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT);
        i.putExtra(WifiManager.EXTRA_NETWORK_INFO, ni);
        mSticky.accept(i);
    }

    private void tellScanned(boolean ok) {
        Consumer<Intent> b = mBroadcaster;
        if (b != null) {
            Intent i = new Intent(WifiManager.SCAN_RESULTS_AVAILABLE_ACTION);
            i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT);
            i.putExtra(WifiManager.EXTRA_RESULTS_UPDATED, ok);
            b.accept(i);
        }
        if (!ok) {
            return;
        }
        for (int n = mScanCallbacks.beginBroadcast() - 1; n >= 0; n--) {
            try {
                mScanCallbacks.getBroadcastItem(n).onScanResultsAvailable();
            } catch (RemoteException e) {
                // The list forgets it.
            }
        }
        mScanCallbacks.finishBroadcast();
    }

    /** The package was removed, or its data cleared. */
    Map<String, Integer> forgetPackage(String packageName) {
        int n = mNetworks.forget(packageName);
        return n == 0 ? Map.of() : Map.of("Wi-Fi networks", n);
    }

    /** The PC's Wi-Fi network, the default one or not; null for none. */
    private NetworkState pcs() {
        for (List<NetworkState> l : List.of(mControl.networks(), mControl.otherNetworks())) {
            for (NetworkState n : l) {
                if (!n.isVpn() && n.transports.contains("wifi")) {
                    return n;
                }
            }
        }
        return null;
    }

    /** The Wi-Fi network of an app: one joined for it, or the PC's. */
    private NetworkState networkOf(String packageName) {
        NetworkState own = mRequests.networkOf(packageName);
        return own != null ? own : pcs();
    }

    private BrokerCodec.Caller caller(String packageName) {
        int uid = Binder.getCallingUid();
        return uid < Process.FIRST_APPLICATION_UID ? new BrokerCodec.Caller(uid, "android")
                : Broker.caller(mControl, packageName);
    }

    /** The importance of a process ({@code ActivityManager}). */
    void setImportance(java.util.function.IntUnaryOperator ofPid) {
        mImportance = ofPid;
    }

    private volatile java.util.function.IntUnaryOperator mImportance;

    /** Whether the user sees the calling app, or its foreground service. */
    private boolean seen() {
        java.util.function.IntUnaryOperator i = mImportance;
        return i != null && i.applyAsInt(Binder.getCallingPid())
                <= android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE;
    }

    private static void enforceChange() {
        enforce(android.Manifest.permission.CHANGE_WIFI_STATE);
    }

    /** Whether the calling app may still manage networks of its own. */
    private boolean mayConfigure() {
        return WifiRules.mayConfigure(mInfos.targetSdk(Binder.getCallingUid()));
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

    private static void enforce(String permission) {
        int uid = Binder.getCallingUid();
        if (uid != Process.SYSTEM_UID && Permissions.check(permission, uid)
                != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException(
                    "WifiService: uid " + uid + " does not have " + permission + ".");
        }
    }

    private static void enforceAccess() {
        enforce(android.Manifest.permission.ACCESS_WIFI_STATE);
    }

    private Control.WifiSpec wifi() {
        Control.WifiSpec w = mControl.wifi();
        return w != null ? w : new Control.WifiSpec("absent", null);
    }

    private int state() {
        switch (mLink.state()) {
            case WifiWire.ON:
                return WifiManager.WIFI_STATE_ENABLED;
            case WifiWire.OFF:
            case WifiWire.ABSENT:
                return WifiManager.WIFI_STATE_DISABLED;
            default:
                // Windows' Wi-Fi service does not answer.
                return wifi().link.equals("connected") ? WifiManager.WIFI_STATE_ENABLED
                        : wifi().link.equals("disconnected") ? WifiManager.WIFI_STATE_UNKNOWN
                        : WifiManager.WIFI_STATE_DISABLED;
        }
    }

    @Override
    public int getWifiEnabledState() {
        enforceAccess();
        return state();
    }

    /** Whether the radio is on; null when Windows does not say. */
    Boolean on() {
        int s = state();
        return s == WifiManager.WIFI_STATE_UNKNOWN ? null
                : Boolean.valueOf(s == WifiManager.WIFI_STATE_ENABLED);
    }

    @Override
    public boolean setWifiEnabled(String packageName, boolean enable) {
        return false;
    }

    @Override
    public WifiInfo getConnectionInfo(String callingPackage, String callingFeatureId) {
        enforceAccess();
        BrokerCodec.Caller caller = caller(callingPackage);
        NetworkState n = networkOf(caller.packageName);
        if (n == null) {
            return WifiInfos.none(mInfos.mayKnowNetworks(caller.uid));
        }
        WifiWire.Current c = mInfos.current(caller.uid, caller.packageName);
        int id = -1;
        if (mayConfigure() && c != null) {
            id = c.joined == 0 ? WifiNetworks.THE_PCS : mNetworks.configOf(caller.uid, c.joined);
        }
        return WifiInfos.info(n, c, id);
    }

    /** An IPv4 address as DhcpInfo holds it, little-endian; 0 for another. */
    private static int ipv4(String address) {
        try {
            byte[] a = address.indexOf(':') < 0 ? InetAddress.getByName(address).getAddress()
                    : new byte[0];
            return a.length != 4 ? 0 : (a[0] & 0xff) | (a[1] & 0xff) << 8 | (a[2] & 0xff) << 16
                    | (a[3] & 0xff) << 24;
        } catch (java.net.UnknownHostException e) {
            return 0;
        }
    }

    @Override
    public DhcpInfo getDhcpInfo(String packageName) {
        enforceAccess();
        DhcpInfo d = new DhcpInfo();
        NetworkState n = networkOf(caller(packageName).packageName);
        if (n == null) {
            return d;
        }
        for (String a : n.addresses) {
            int slash = a.indexOf('/');
            int ip = ipv4(a.substring(0, slash));
            if (ip != 0 && d.ipAddress == 0) {
                d.ipAddress = ip;
                int prefix = Integer.parseInt(a.substring(slash + 1));
                d.netmask = prefix == 0 ? 0 : Integer.reverseBytes(-1 << (32 - prefix));
            }
        }
        for (String g : n.gateways) {
            d.gateway = d.gateway != 0 ? d.gateway : ipv4(g);
        }
        for (String s : n.dns) {
            int ip = ipv4(s);
            if (d.dns1 == 0) {
                d.dns1 = ip;
            } else if (d.dns2 == 0) {
                d.dns2 = ip;
            }
        }
        return d;
    }

    @Override
    public boolean startScan(String packageName, String featureId) {
        enforceChange();
        BrokerCodec.Caller caller = caller(packageName);
        return mInfos.mayKnowNetworks(caller.uid) && mLink.scan(caller);
    }

    @Override
    public ParceledListSlice getScanResults(String callingPackage, String callingFeatureId) {
        enforceAccess();
        BrokerCodec.Caller caller = caller(callingPackage);
        List<ScanResult> out = new ArrayList<>();
        if (mInfos.mayKnowNetworks(caller.uid)) {
            long now = SystemClock.elapsedRealtime();
            for (WifiWire.Heard h : mLink.results(caller).heard) {
                out.add(scanResult(h, now));
            }
        }
        return new ParceledListSlice<>(out);
    }

    private static ScanResult scanResult(WifiWire.Heard h, long now) {
        ScanResult r = new ScanResult();
        WifiSsid ssid = WifiSsid.fromBytes(h.ssid);
        r.setWifiSsid(ssid);
        // The old field: text without quotes, as Android fills it.
        CharSequence text = ssid.getUtf8Text();
        r.SSID = text != null ? text.toString() : WifiManager.UNKNOWN_SSID;
        r.BSSID = WifiRules.mac(h.bssid);
        r.level = h.rssi;
        r.frequency = h.frequency;
        r.capabilities = h.capabilities;
        r.timestamp = Math.max(0, now - h.ageMs) * 1000;
        r.seen = System.currentTimeMillis() - h.ageMs;
        List<ScanResult.InformationElement> all = new ArrayList<>();
        WifiRules.elements(h.elements, (id, ext, content) ->
                all.add(new ScanResult.InformationElement(id, ext, content)));
        r.informationElements = all.toArray(new ScanResult.InformationElement[0]);
        return r;
    }

    @Override
    public void registerScanResultsCallback(IScanResultsCallback callback) {
        enforceAccess();
        if (callback == null) {
            throw new IllegalArgumentException("callback must not be null");
        }
        mScanCallbacks.register(callback);
    }

    @Override
    public void unregisterScanResultsCallback(IScanResultsCallback callback) {
        enforceAccess();
        mScanCallbacks.unregister(callback);
    }

    /**
     * The networks of an app that targets API 28 or lower; its own, and for
     * one that may know it the PC's, by name only.
     */
    @Override
    public ParceledListSlice getConfiguredNetworks(String packageName, String featureId,
            boolean callerNetworksOnly) {
        enforceAccess();
        BrokerCodec.Caller caller = caller(packageName);
        if (!mayConfigure()) {
            return new ParceledListSlice<>(Collections.emptyList());
        }
        List<WifiConfiguration> out = new ArrayList<>();
        if (!mInfos.mayKnowNetworks(caller.uid)) {
            return new ParceledListSlice<>(out);
        }
        WifiWire.Current c = callerNetworksOnly ? null
                : mInfos.current(caller.uid, caller.packageName);
        if (c != null && c.joined == 0) {
            WifiConfiguration own = new WifiConfiguration();
            own.networkId = WifiNetworks.THE_PCS;
            own.SSID = WifiSsid.fromBytes(c.ssid).toString();
            own.status = WifiConfiguration.Status.CURRENT;
            out.add(own);
        }
        out.addAll(mNetworks.list(caller.uid));
        return new ParceledListSlice<>(out);
    }

    /** -1: the network was not added. */
    @Override
    public int addOrUpdateNetwork(WifiConfiguration config, String packageName, Bundle extras) {
        enforceChange();
        BrokerCodec.Caller caller = caller(packageName);
        return mayConfigure() ? mNetworks.add(caller, config) : -1;
    }

    @Override
    public boolean removeNetwork(int netId, String packageName) {
        enforceChange();
        int uid = caller(packageName).uid;
        return mayConfigure() && mNetworks.remove(uid, netId);
    }

    @Override
    public boolean enableNetwork(int netId, boolean disableOthers, String packageName) {
        enforceChange();
        BrokerCodec.Caller caller = caller(packageName);
        return mayConfigure() && mNetworks.enable(caller, seen(), netId, disableOthers);
    }

    /** Nothing joins by itself here: one is off until it is enabled. */
    @Override
    public boolean disableNetwork(int netId, String packageName) {
        enforceChange();
        caller(packageName);
        return mayConfigure() && netId != WifiNetworks.THE_PCS;
    }

    /** Leaves the app's own network; the user's stays. */
    @Override
    public boolean disconnect(String packageName) {
        enforceChange();
        int uid = caller(packageName).uid;
        return mayConfigure() && mNetworks.disconnect(uid);
    }

    @Override
    public boolean reconnect(String packageName) {
        enforceChange();
        caller(packageName);
        return mayConfigure() && wifi().link.equals("connected");
    }

    @Override
    public boolean reassociate(String packageName) {
        return reconnect(packageName);
    }

    @Override
    public int addNetworkSuggestions(List suggestions, String packageName, String featureId) {
        enforceChange();
        BrokerCodec.Caller caller = caller(packageName);
        @SuppressWarnings("unchecked")
        List<WifiNetworkSuggestion> l = suggestions;
        return mNetworks.suggest(caller.uid, caller.packageName, seen(), l);
    }

    @Override
    public int removeNetworkSuggestions(List suggestions, String packageName, int action) {
        enforceChange();
        @SuppressWarnings("unchecked")
        List<WifiNetworkSuggestion> l = suggestions;
        return mNetworks.unsuggest(caller(packageName).packageName, l);
    }

    @Override
    public ParceledListSlice getNetworkSuggestions(String packageName) {
        enforceAccess();
        return new ParceledListSlice<>(mNetworks.suggestions(caller(packageName).packageName));
    }

    @Override
    public ParceledListSlice getPasspointConfigurations(String packageName) {
        return new ParceledListSlice<>(Collections.emptyList());
    }

    @Override
    public int getWifiApEnabledState() {
        enforceAccess();
        return WifiManager.WIFI_AP_STATE_DISABLED;
    }

    @Override
    public int startLocalOnlyHotspot(ILocalOnlyHotspotCallback callback, String packageName,
            String featureId, SoftApConfiguration config, Bundle extras,
            boolean isCalledFromSystemApi) {
        return WifiManager.LocalOnlyHotspotCallback.ERROR_GENERIC;
    }

    @Override
    public boolean isScanAlwaysAvailable() {
        enforceAccess();
        return false;
    }

    @Override
    public boolean acquireWifiLock(IBinder lock, int lockType, String tag, WorkSource ws,
            String packageName, Bundle extras) {
        if (lock == null) {
            throw new IllegalArgumentException("lock must not be null");
        }
        enforce(android.Manifest.permission.WAKE_LOCK);
        IBinder.DeathRecipient r = () -> {
            synchronized (mLocks) {
                mLocks.remove(lock);
            }
        };
        synchronized (mLocks) {
            try {
                lock.linkToDeath(r, 0);
            } catch (RemoteException e) {
                return false;
            }
            IBinder.DeathRecipient old = mLocks.put(lock, r);
            if (old != null) {
                lock.unlinkToDeath(old, 0);
            }
        }
        return true;
    }

    @Override
    public void updateWifiLockWorkSource(IBinder lock, WorkSource ws, String packageName,
            Bundle extras) {
    }

    @Override
    public boolean releaseWifiLock(IBinder lock) {
        enforce(android.Manifest.permission.WAKE_LOCK);
        synchronized (mLocks) {
            IBinder.DeathRecipient r = mLocks.remove(lock);
            if (r == null) {
                return false;
            }
            lock.unlinkToDeath(r, 0);
            return true;
        }
    }

    @Override
    public void acquireMulticastLock(IBinder lock, String tag, String attributionTag,
            String packageName) {
        if (lock == null) {
            throw new IllegalArgumentException("lock must not be null");
        }
        enforce(android.Manifest.permission.CHANGE_WIFI_MULTICAST_STATE);
        IBinder.DeathRecipient r = () -> {
            synchronized (mMulticastLocks) {
                mMulticastLocks.remove(lock);
            }
        };
        synchronized (mMulticastLocks) {
            try {
                lock.linkToDeath(r, 0);
            } catch (RemoteException e) {
                return;
            }
            IBinder.DeathRecipient old = mMulticastLocks.put(lock, r);
            if (old != null) {
                lock.unlinkToDeath(old, 0);
            }
        }
    }

    @Override
    public void releaseMulticastLock(IBinder lock, String tag) {
        enforce(android.Manifest.permission.CHANGE_WIFI_MULTICAST_STATE);
        synchronized (mMulticastLocks) {
            IBinder.DeathRecipient r = mMulticastLocks.remove(lock);
            if (r != null) {
                lock.unlinkToDeath(r, 0);
            }
        }
    }

    /** Held multicast locks (tests and dumps). */
    public int heldMulticastLocks() {
        synchronized (mMulticastLocks) {
            return mMulticastLocks.size();
        }
    }

    /** Held Wi-Fi locks (tests and dumps). */
    public int heldLocks() {
        synchronized (mLocks) {
            return mLocks.size();
        }
    }

    /** Android's config_wifiRssiLevelThresholds: the strengths (dBm) levels 1 to 4 begin at. */
    private static final int[] RSSI_LEVELS = {-88, -77, -66, -55};

    /**
     * RssiUtil.calculateSignalLevel. WifiManager.getMaxSignalLevel asks it
     * too, and apps divide by that.
     */
    @Override
    public int calculateSignalLevel(int rssi) {
        int level = 0;
        while (level < RSSI_LEVELS.length && rssi >= RSSI_LEVELS[level]) {
            level++;
        }
        return level;
    }

    /** Every Wi-Fi adapter has it; a PC without one has no band. */
    @Override
    public boolean is24GHzBandSupported() {
        return !wifi().link.equals("absent");
    }
}
