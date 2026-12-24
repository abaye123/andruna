package org.andruna.server;

import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.BitSet;
import java.util.List;
import java.util.function.Predicate;

/**
 * What of Android's Wi-Fi rules needs no framework (ADR 0267); the host
 * tests run it.
 */
final class WifiRules {
    private WifiRules() {}

    private static final int Q = 29;
    /** The most networks one join may name. */
    static final int MAX_TARGETS = 64;

    // WifiConfiguration.KeyMgmt.
    private static final int KM_NONE = 0;
    private static final int KM_WPA_PSK = 1;
    private static final int KM_WPA2_PSK = 4;
    private static final int KM_SAE = 8;
    private static final int KM_OWE = 9;

    /**
     * Whether an app may know the networks around the user: from API 29 on
     * with precise location, before with either (WifiPermissionsUtil).
     */
    static boolean mayKnowNetworks(int targetSdk, boolean fine, boolean coarse) {
        return fine || (coarse && targetSdk < Q);
    }

    /** Whether the calls Android took from apps that target API 29 work. */
    static boolean mayConfigure(int targetSdk) {
        return targetSdk < Q;
    }

    /**
     * The bytes of a configuration's SSID: text in quotes, or hex digits;
     * null for neither.
     */
    static byte[] ssid(String s) {
        if (s == null) {
            return null;
        }
        byte[] b;
        if (s.length() >= 2 && s.startsWith("\"") && s.endsWith("\"")) {
            b = s.substring(1, s.length() - 1).getBytes(StandardCharsets.UTF_8);
        } else {
            b = hex(s);
        }
        return b == null || b.length == 0 || b.length > 32 ? null : b;
    }

    private static byte[] hex(String s) {
        if (s.length() % 2 != 0) {
            return null;
        }
        byte[] b = new byte[s.length() / 2];
        for (int i = 0; i < b.length; i++) {
            int hi = Character.digit(s.charAt(2 * i), 16);
            int lo = Character.digit(s.charAt(2 * i + 1), 16);
            if (hi < 0 || lo < 0) {
                return null;
            }
            b[i] = (byte) (hi << 4 | lo);
        }
        return b;
    }

    /** A configuration's password without its quotes; a raw key as it is. */
    static String key(String psk) {
        if (psk == null) {
            return "";
        }
        return psk.length() >= 2 && psk.startsWith("\"") && psk.endsWith("\"")
                ? psk.substring(1, psk.length() - 1) : psk;
    }

    /**
     * How a configuration's network is joined ({@link WifiWire#OPEN} and
     * the like); -1 for a security Andruna does not join (accounts, WEP).
     */
    static int security(BitSet keyManagement, String psk, String[] wepKeys) {
        if (keyManagement.get(KM_WPA_PSK) || keyManagement.get(KM_WPA2_PSK)) {
            return WifiWire.WPA2;
        }
        if (keyManagement.get(KM_SAE)) {
            return WifiWire.WPA3;
        }
        if (keyManagement.get(KM_OWE)) {
            return WifiWire.OWE;
        }
        boolean wep = false;
        for (String k : wepKeys != null ? wepKeys : new String[0]) {
            wep |= k != null;
        }
        if (wep) {
            return -1;
        }
        if (keyManagement.isEmpty()) {
            // An old app that set nothing: by its password.
            return psk != null ? WifiWire.WPA2 : WifiWire.OPEN;
        }
        return keyManagement.get(KM_NONE) ? WifiWire.OPEN : -1;
    }

    /** An SSID as text; null when it is not UTF-8. */
    static String text(byte[] ssid) {
        try {
            return StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(ssid)).toString();
        } catch (CharacterCodingException e) {
            return null;
        }
    }

    /**
     * The networks of a request among the ones heard, each once, the
     * strongest first. {@code access} is null when any access point of a
     * network will do.
     */
    static List<WifiWire.Target> matches(List<WifiWire.Heard> heard, Predicate<String> name,
            Predicate<WifiWire.Heard> access) {
        List<WifiWire.Heard> sorted = new ArrayList<>(heard);
        sorted.sort((a, b) -> Integer.compare(b.rssi, a.rssi));
        List<WifiWire.Target> out = new ArrayList<>();
        for (WifiWire.Heard h : sorted) {
            String text = h.ssid.length > 0 ? text(h.ssid) : null;
            if (text == null || !name.test(text) || (access != null && !access.test(h))) {
                continue;
            }
            WifiWire.Target t = null;
            for (WifiWire.Target o : out) {
                if (Arrays.equals(o.ssid, h.ssid)) {
                    t = o;
                }
            }
            if (t == null) {
                if (out.size() == MAX_TARGETS) {
                    continue;
                }
                t = new WifiWire.Target(h.ssid, new ArrayList<>());
                out.add(t);
            }
            if (access != null) {
                t.bssids.add(h.bssid);
            }
        }
        return out;
    }

    /** Information elements: id, extension id (0 for none) and content. */
    interface ElementSink {
        void element(int id, int idExt, byte[] content);
    }

    /** Walks the elements as they were received; stops at one that is cut. */
    static void elements(byte[] b, ElementSink sink) {
        int at = 0;
        while (at + 2 <= b.length) {
            int id = b[at] & 0xff;
            int len = b[at + 1] & 0xff;
            at += 2;
            if (at + len > b.length) {
                return;
            }
            if (id == 255 && len > 0) {
                sink.element(id, b[at] & 0xff, Arrays.copyOfRange(b, at + 1, at + len));
            } else {
                sink.element(id, 0, Arrays.copyOfRange(b, at, at + len));
            }
            at += len;
        }
    }

    static String mac(byte[] b) {
        StringBuilder s = new StringBuilder(17);
        for (byte x : b) {
            if (s.length() > 0) {
                s.append(':');
            }
            s.append(Character.forDigit((x >> 4) & 15, 16)).append(Character.forDigit(x & 15, 16));
        }
        return s.toString();
    }
}
