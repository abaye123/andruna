package org.andruna.server;

import android.net.DhcpInfo;
import android.net.wifi.ILocalOnlyHotspotCallback;
import android.net.wifi.IWifiManager;
import android.net.wifi.SoftApConfiguration;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.os.WorkSource;

import com.android.modules.utils.ParceledListSlice;

import org.andruna.server.gen.UnsupportedIWifiManager;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * {@code wifi} (ADR 0124): the PC's Wi-Fi adapter as Windows reports it to
 * sysd ({@code wifi} control line, at the system server's start and when it
 * changes). Wi-Fi is Windows' to manage: apps see its state and cannot
 * change it. On a PC without an adapter the service answers as Android does
 * while Wi-Fi is switched off.
 *
 * <ul>
 *   <li>State: enabled when the adapter is connected; unknown when an
 *       adapter is present but not connected (Andruna does not read the
 *       radio state); disabled without an adapter.
 *   <li>Connection info: the adapter's IPv4 address; the SSID and BSSID
 *       are redacted (WifiManager.UNKNOWN_SSID, the default MAC) and the
 *       signal is invalid, as Android answers an app without location
 *       access; no network id. Andruna does not read them from Windows.
 *   <li>Scans: none (startScan false, no results).
 *   <li>Networks: none configured or suggested; adding one fails
 *       (addNetwork -1, addNetworkSuggestions ERROR_INTERNAL).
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
 * connection, scan results and networks; WAKE_LOCK for Wi-Fi locks;
 * CHANGE_WIFI_MULTICAST_STATE for multicast locks (SecurityException
 * otherwise).
 *
 * <p>Other methods: Android's unsupported path ({@link Coverage}).
 */
public final class WifiService extends UnsupportedIWifiManager {
    public static final String NAME = "wifi";

    private final Control mControl;
    private final Coverage mCoverage;
    private final Map<IBinder, IBinder.DeathRecipient> mLocks = new HashMap<>();
    private final Map<IBinder, IBinder.DeathRecipient> mMulticastLocks = new HashMap<>();

    public WifiService(Control control) {
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), IWifiManager.Stub.class);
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

    @Override
    public int getWifiEnabledState() {
        enforceAccess();
        Boolean on = on(mControl.wifi());
        return on == null ? WifiManager.WIFI_STATE_UNKNOWN
                : on ? WifiManager.WIFI_STATE_ENABLED : WifiManager.WIFI_STATE_DISABLED;
    }

    /**
     * Whether the adapter sysd reported is on; null when it is not
     * connected, since Windows does not say then whether its radio is on.
     */
    static Boolean on(Control.WifiSpec w) {
        return w != null && "disconnected".equals(w.link) ? null
                : Boolean.valueOf(w != null && "connected".equals(w.link));
    }

    @Override
    public boolean setWifiEnabled(String packageName, boolean enable) {
        return false;
    }

    @Override
    public WifiInfo getConnectionInfo(String callingPackage, String callingFeatureId) {
        enforceAccess();
        WifiInfo info = new WifiInfo.Builder()
                .setRssi(WifiInfo.INVALID_RSSI)
                .setNetworkId(-1)
                .build();
        Control.WifiSpec w = wifi();
        if (w.link.equals("connected") && w.ipv4 != null) {
            try {
                InetAddress a = InetAddress.getByName(w.ipv4);
                if (a instanceof Inet4Address) {
                    info.setInetAddress(a);
                }
            } catch (java.net.UnknownHostException e) {
                // Not a numeric address: no address.
            }
        }
        return info;
    }

    @Override
    public DhcpInfo getDhcpInfo(String packageName) {
        enforceAccess();
        DhcpInfo d = new DhcpInfo();
        Control.WifiSpec w = wifi();
        if (w.link.equals("connected") && w.ipv4 != null) {
            try {
                byte[] a = InetAddress.getByName(w.ipv4).getAddress();
                // DhcpInfo holds addresses little-endian, as Android does.
                d.ipAddress = (a[0] & 0xff) | (a[1] & 0xff) << 8 | (a[2] & 0xff) << 16
                        | (a[3] & 0xff) << 24;
            } catch (java.net.UnknownHostException e) {
                // No address.
            }
        }
        return d;
    }

    @Override
    public boolean startScan(String packageName, String featureId) {
        return false;
    }

    @Override
    public ParceledListSlice getScanResults(String callingPackage, String callingFeatureId) {
        enforceAccess();
        return new ParceledListSlice<>(Collections.emptyList());
    }

    @Override
    public ParceledListSlice getConfiguredNetworks(String packageName, String featureId,
            boolean callerNetworksOnly) {
        enforceAccess();
        return new ParceledListSlice<>(Collections.emptyList());
    }

    /** -1: the network was not added. */
    @Override
    public int addOrUpdateNetwork(WifiConfiguration config, String packageName, Bundle extras) {
        return -1;
    }

    @Override
    public int addNetworkSuggestions(List suggestions, String packageName, String featureId) {
        return WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_INTERNAL;
    }

    /** An empty list removes all suggestions, of which there are none. */
    @Override
    public int removeNetworkSuggestions(List suggestions, String packageName, int action) {
        return suggestions == null || suggestions.isEmpty()
                ? WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS
                : WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_REMOVE_INVALID;
    }

    @Override
    public ParceledListSlice getNetworkSuggestions(String packageName) {
        return new ParceledListSlice<>(Collections.emptyList());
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
