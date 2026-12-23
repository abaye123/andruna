package org.andruna.server;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Objects;
import java.util.TreeSet;

/**
 * One network apps have, as sysd reports it (the {@code network} control
 * line, crates/andruna-sysd/src/network, ADR 0188). Plain Java, so the host
 * tests run it.
 *
 * <p>A VPN is listed before the network that carries it and gets its
 * transports, and its cost and roaming when they are worse, as Android's
 * {@code applyUnderlyingCapabilities} does.
 */
public final class NetworkState {
    /** The fields of one network in the line. */
    private static final int FIELDS = 11;

    /** Android's network id. */
    public final int id;
    /** {@code local}, {@code captive} or {@code internet}. */
    public final String level;
    public final boolean metered;
    public final boolean roaming;
    /**
     * {@code wifi}, {@code ethernet}, {@code cellular}, {@code bluetooth},
     * {@code vpn}; sorted, empty for an adapter of another kind.
     */
    public final List<String> transports;
    /** The interface's name ({@code wlan0}). */
    public final String iface;
    public final int mtu;
    /** {@code address/prefix}. */
    public final List<String> addresses;
    /** Default gateways; none for a link that is the route itself. */
    public final List<String> gateways;
    public final List<String> dns;
    /** The DNS search domain, or null. */
    public final String domain;

    private NetworkState(String[] w, int at, NetworkState below) {
        id = Integer.parseInt(w[at]);
        level = w[at + 1];
        metered = w[at + 2].equals("metered") || (below != null && below.metered);
        roaming = w[at + 3].equals("roaming") || (below != null && below.roaming);
        TreeSet<String> t = new TreeSet<>();
        if (!w[at + 4].equals("other")) {
            t.add(w[at + 4]);
        }
        if (below != null) {
            t.addAll(below.transports);
        }
        transports = Collections.unmodifiableList(new ArrayList<>(t));
        iface = w[at + 5];
        mtu = Integer.parseInt(w[at + 6]);
        addresses = list(w[at + 7]);
        gateways = list(w[at + 8]);
        dns = list(w[at + 9]);
        domain = w[at + 10].equals("-") ? null : w[at + 10];
    }

    private static List<String> list(String s) {
        return s.equals("-") ? Collections.emptyList()
                : Collections.unmodifiableList(Arrays.asList(s.split(",")));
    }

    /**
     * The networks of a {@code network} line split into words, the default
     * one first, or of a {@code network-others} line, where no network
     * carries another; null for a line that is not one.
     */
    public static List<NetworkState> parse(String[] w) {
        try {
            int n = Integer.parseInt(w[1]);
            if (n < 0 || w.length != 2 + n * FIELDS) {
                return null;
            }
            List<NetworkState> out = new ArrayList<>();
            NetworkState below = null;
            for (int i = n - 1; i >= 0; i--) {
                int at = 2 + i * FIELDS;
                // Only a VPN is carried by the network after it.
                boolean vpn = w[at + 4].equals("vpn") && w[0].equals("network");
                NetworkState s = new NetworkState(w, at, vpn ? below : null);
                out.add(0, s);
                below = s;
            }
            return Collections.unmodifiableList(out);
        } catch (NumberFormatException | ArrayIndexOutOfBoundsException e) {
            return null;
        }
    }

    public boolean isVpn() {
        return transports.contains("vpn");
    }

    /** Whether Windows says the internet is reachable. */
    public boolean validated() {
        return level.equals("internet");
    }

    /** Whether {@code o} has the same NetworkCapabilities. */
    public boolean sameCapabilities(NetworkState o) {
        return level.equals(o.level) && metered == o.metered && roaming == o.roaming
                && transports.equals(o.transports);
    }

    /** Whether {@code o} has the same LinkProperties. */
    public boolean sameLink(NetworkState o) {
        return iface.equals(o.iface) && mtu == o.mtu && addresses.equals(o.addresses)
                && gateways.equals(o.gateways) && dns.equals(o.dns)
                && Objects.equals(domain, o.domain);
    }

    @Override
    public String toString() {
        return id + " " + transports + " " + level + (metered ? " metered" : "")
                + (roaming ? " roaming" : "");
    }
}
