package org.andruna.server;

import android.Manifest;
import android.app.AppOpsManager;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.net.wifi.SupplicantState;
import android.net.wifi.WifiInfo;
import android.os.Build;
import android.os.Process;

import java.net.InetAddress;
import java.net.UnknownHostException;

/**
 * The {@code WifiInfo} of a network for an app (ADR 0267). The name, the
 * access point and the signal come from Windows only for an app that may
 * know them (location, by target SDK): Windows may ask the user for its own
 * location consent at that moment. Every other app gets what Android gives
 * it: {@code <unknown ssid>} and 02:00:00:00:00:00.
 */
final class WifiInfos {
    private final Control mControl;
    private final Packages mPackages;
    private final WifiLink mLink;
    private final AppOpsService mOps;

    WifiInfos(Control control, Packages packages, WifiLink link, AppOpsService ops) {
        mOps = ops;
        mControl = control;
        mPackages = packages;
        mLink = link;
    }

    /** The lowest target SDK of the packages of {@code uid}. */
    int targetSdk(int uid) {
        int t = Integer.MAX_VALUE;
        if (uid >= Process.FIRST_APPLICATION_UID) {
            for (Control.Pkg p : mControl.packagesForUid(uid)) {
                ApplicationInfo ai = mPackages.applicationInfo(p.name, 0);
                if (ai != null) {
                    t = Math.min(t, ai.targetSdkVersion);
                }
            }
        }
        return t == Integer.MAX_VALUE ? Build.VERSION.SDK_INT : t;
    }

    private boolean mayUse(String permission, int op, int uid) {
        return Permissions.check(permission, uid) == PackageManager.PERMISSION_GRANTED
                && mOps.modeNow(op, uid) == AppOpsManager.MODE_ALLOWED;
    }

    /**
     * Whether {@code uid} may know the networks around the user, now: an app
     * allowed only while in use may not in the background (ADR 0248).
     */
    boolean mayKnowNetworks(int uid) {
        return WifiRules.mayKnowNetworks(targetSdk(uid),
                mayUse(Manifest.permission.ACCESS_FINE_LOCATION,
                        AppOpsManager.OP_FINE_LOCATION, uid),
                mayUse(Manifest.permission.ACCESS_COARSE_LOCATION,
                        AppOpsManager.OP_COARSE_LOCATION, uid));
    }

    /** Android's security type for {@link WifiWire}'s. */
    private static int securityType(int s) {
        switch (s) {
            case WifiWire.OPEN:
                return WifiInfo.SECURITY_TYPE_OPEN;
            case WifiWire.OWE:
                return WifiInfo.SECURITY_TYPE_OWE;
            case WifiWire.WPA2:
                return WifiInfo.SECURITY_TYPE_PSK;
            case WifiWire.WPA3:
                return WifiInfo.SECURITY_TYPE_SAE;
            default:
                return WifiInfo.SECURITY_TYPE_UNKNOWN;
        }
    }

    /**
     * No network. Android redacts this too: an app that may not know the
     * networks ({@code known} false) cannot tell from the access point.
     */
    static WifiInfo none(boolean known) {
        WifiInfo.Builder b = new WifiInfo.Builder().setRssi(WifiInfo.INVALID_RSSI)
                .setNetworkId(-1);
        return (known ? b : b.setBssid(WifiInfo.DEFAULT_MAC_ADDRESS)).build();
    }

    /** What an app that may know it learns of its network; null for none. */
    WifiWire.Current current(int uid, String packageName) {
        return mayKnowNetworks(uid) ? mLink.connection(new BrokerCodec.Caller(uid,
                packageName != null ? packageName : "android")) : null;
    }

    /** The info of network {@code n}; {@code c} null for what is redacted. */
    static WifiInfo info(NetworkState n, WifiWire.Current c, int networkId) {
        WifiInfo.Builder b = new WifiInfo.Builder().setNetworkId(networkId);
        if (c != null) {
            b.setSsid(c.ssid).setBssid(WifiRules.mac(c.bssid)).setRssi(c.rssi)
                    .setCurrentSecurityType(securityType(c.security));
        } else {
            b.setBssid(WifiInfo.DEFAULT_MAC_ADDRESS).setRssi(WifiInfo.INVALID_RSSI);
        }
        WifiInfo info = b.build();
        info.setSupplicantState(SupplicantState.COMPLETED);
        if (c != null) {
            if (c.frequency > 0) {
                info.setFrequency(c.frequency);
            }
            if (c.txKbps > 0) {
                info.setLinkSpeed(c.txKbps / 1000);
                info.setTxLinkSpeedMbps(c.txKbps / 1000);
            }
            if (c.rxKbps > 0) {
                info.setRxLinkSpeedMbps(c.rxKbps / 1000);
            }
        }
        for (String a : n.addresses) {
            if (a.indexOf(':') < 0) {
                try {
                    info.setInetAddress(InetAddress.getByName(a.substring(0, a.indexOf('/'))));
                    break;
                } catch (UnknownHostException e) {
                    // Not a numeric address: no address.
                }
            }
        }
        return info;
    }

    /** The transport info of network {@code n}; {@code location}: with its name. */
    WifiInfo of(int uid, String packageName, NetworkState n, boolean location) {
        return info(n, location ? current(uid, packageName) : null, -1);
    }
}
