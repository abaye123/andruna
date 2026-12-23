package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/**
 * Host test of {@link NetworkState} and {@link NetworkCallbacks}: the
 * networks of sysd's line, and which callback hears what, in Android's
 * order (ADR 0188). A request is named by what it asks for.
 */
public final class NetworkCallbacksTest {
    private static final String WIFI_LINK =
            " wlan0 1500 192.168.1.7/24,fe80::7/64 192.168.1.1 192.168.1.1 lan";
    private static final String WIFI = " 100 internet unmetered home wifi" + WIFI_LINK;
    private static final String CABLE =
            " 101 internet unmetered home ethernet eth0 1500 10.0.0.7/24 10.0.0.1 10.0.0.1 -";
    private static final String VPN =
            " 102 internet unmetered home vpn tun0 1280 10.9.0.2/32 - 10.9.0.1 -";

    private static void check(boolean ok, Object what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static List<NetworkState> nets(String... n) {
        List<NetworkState> l = NetworkState.parse(("network " + n.length + String.join("", n)).split(" "));
        check(l != null && l.size() == n.length, String.join("|", n));
        return l;
    }

    private static final List<String> sGot = new ArrayList<>();

    private static NetworkCallbacks<String> callbacks() {
        sGot.clear();
        return new NetworkCallbacks<>((request, n) -> {
            for (String need : request.split("\\+")) {
                boolean has;
                switch (need) {
                    case "not_vpn":
                        has = !n.isVpn();
                        break;
                    case "validated":
                        has = n.validated();
                        break;
                    case "unmetered":
                        has = !n.metered;
                        break;
                    case "any":
                    case "tied":
                        has = true;
                        break;
                    default:
                        has = n.transports.contains(need);
                }
                if (!has) {
                    return false;
                }
            }
            return true;
        }, new Collector(), (request, networks, others) -> {
            // "tied" stands for a request of an app tied to one network.
            return request.startsWith("tied") ? NetworkCallbacks.only(sTied, networks, others)
                    : networks;
        });
    }

    /** The network of the app whose requests start with "tied". */
    private static int sTied;

    private static final class Collector implements NetworkCallbacks.Sink<String> {
            @Override
            public void callback(String r, NetworkCallbacks.What what, NetworkState n) {
                sGot.add(r + " " + what + " " + n.id);
            }

            @Override
            public void legacy(NetworkState n, boolean connected, boolean none) {
                sGot.add("broadcast " + (connected ? "CONNECTED " : "DISCONNECTED ") + n.id
                        + (none ? " none" : ""));
            }
    }

    private static void got(String... want) {
        check(sGot.equals(List.of(want)), "got " + sGot + ", want " + List.of(want));
        sGot.clear();
    }

    /** Networks beside the default one (ADR 0250). */
    private static void others() {
        List<NetworkState> none = List.of();
        // On a network-others line nothing carries a VPN.
        List<NetworkState> line = NetworkState.parse(("network-others 2" + VPN + CABLE).split(" "));
        check(line.get(0).transports.equals(List.of("vpn")), line);

        NetworkCallbacks<String> c = callbacks();
        c.add("any+default", NetworkCallbacks.Kind.DEFAULT);
        c.add("ethernet", NetworkCallbacks.Kind.REQUEST);
        c.add("any", NetworkCallbacks.Kind.LISTEN);
        c.update(nets(WIFI), none);
        sGot.clear();
        // Only who asked for a cable hears of it.
        c.update(nets(WIFI), nets(CABLE));
        got("ethernet AVAILABLE 101");
        check(c.requested(r -> true).equals(java.util.Set.of(101)), c.requested(r -> true));
        check(c.requested(r -> r.equals("any")).isEmpty(), "a listen asks for nothing");
        // It becomes the default one, and the Wi-Fi stays.
        c.update(nets(CABLE), nets(WIFI));
        got("any LOST 100", "any+default AVAILABLE 101", "any AVAILABLE 101",
                "broadcast DISCONNECTED 100", "broadcast CONNECTED 101");
        c.update(nets(WIFI), none);
        got("any+default LOST 101", "ethernet LOST 101", "any LOST 101", "broadcast DISCONNECTED 101 none",
                "any+default AVAILABLE 100", "any AVAILABLE 100", "broadcast CONNECTED 100");
        check(c.requested(r -> true).isEmpty(), "gone");

        // An app tied to the cable has it and nothing else.
        c = callbacks();
        sTied = 101;
        c.add("tied+default", NetworkCallbacks.Kind.DEFAULT);
        c.add("tied+wifi", NetworkCallbacks.Kind.REQUEST);
        c.add("tied", NetworkCallbacks.Kind.LISTEN);
        c.add("any", NetworkCallbacks.Kind.LISTEN);
        c.update(nets(WIFI), nets(CABLE));
        got("tied+default AVAILABLE 101", "any AVAILABLE 100", "tied AVAILABLE 101",
                "broadcast CONNECTED 100");
        // Unplugged: no network, though the PC has one.
        c.update(nets(WIFI), none);
        got("tied+default LOST 101", "tied LOST 101");
        // The user chooses another; nobody else hears of it.
        sTied = 100;
        c.update(nets(WIFI), none);
        got("tied+default AVAILABLE 100", "tied+wifi AVAILABLE 100", "tied AVAILABLE 100");
        c.linkChanged(r -> r.startsWith("tied"));
        got("tied+default LINK 100", "tied+wifi LINK 100", "tied LINK 100");
    }

    private static void lines() {
        NetworkState w = nets(WIFI).get(0);
        check(w.id == 100 && w.validated() && !w.metered && !w.roaming && !w.isVpn(), w);
        check(w.transports.equals(List.of("wifi")) && w.iface.equals("wlan0") && w.mtu == 1500, w);
        check(w.addresses.equals(List.of("192.168.1.7/24", "fe80::7/64")), w.addresses);
        check(w.gateways.equals(List.of("192.168.1.1")) && "lan".equals(w.domain), w);
        // A VPN takes the transports and the worse cost of what carries it.
        List<NetworkState> l = nets(VPN, WIFI.replace("unmetered home", "metered roaming"));
        check(l.get(0).transports.equals(List.of("vpn", "wifi")), l);
        check(l.get(0).metered && l.get(0).roaming && l.get(0).gateways.isEmpty(), l);
        check(l.get(1).transports.equals(List.of("wifi")), l);
        // A network that is being replaced is not carried by anything.
        check(nets(CABLE, WIFI).get(0).transports.equals(List.of("ethernet")), "cable");
        check(nets(" 103 local metered home other eth1 1500 - - - -").get(0)
                .transports.isEmpty(), "other");
        for (String bad : new String[] {"network", "network x", "network 1", "network -1",
                "network 0 1", "network 1" + WIFI + " more",
                "network 1" + WIFI.replace("1500", "big")}) {
            check(NetworkState.parse(bad.split(" ")) == null, bad);
        }
    }

    private static void comesAndGoes() {
        NetworkCallbacks<String> c = callbacks();
        c.add("default", NetworkCallbacks.Kind.DEFAULT);
        c.add("wifi", NetworkCallbacks.Kind.REQUEST);
        c.add("validated", NetworkCallbacks.Kind.LISTEN);
        got();
        check(!c.satisfied("wifi"), "no network yet");
        // A request for a network that did not exist is satisfied.
        c.update(nets(WIFI));
        got("default AVAILABLE 100", "wifi AVAILABLE 100", "validated AVAILABLE 100",
                "broadcast CONNECTED 100");
        check(c.satisfied("wifi"), "satisfied");
        c.add("any", NetworkCallbacks.Kind.LISTEN);
        got("any AVAILABLE 100");
        // The same state is no change.
        c.update(nets(WIFI));
        got();
        c.update(nets());
        got("default LOST 100", "wifi LOST 100", "validated LOST 100", "any LOST 100",
                "broadcast DISCONNECTED 100 none");
        check(c.remove("any") && !c.remove("any") && c.size() == 3, "removed once");
        c.update(nets(WIFI.replace(" 100 ", " 103 ")));
        got("default AVAILABLE 103", "wifi AVAILABLE 103", "validated AVAILABLE 103",
                "broadcast CONNECTED 103");
    }

    private static void properties() {
        NetworkCallbacks<String> c = callbacks();
        c.add("default", NetworkCallbacks.Kind.DEFAULT);
        c.add("unmetered", NetworkCallbacks.Kind.LISTEN);
        c.add("unmetered+any", NetworkCallbacks.Kind.REQUEST);
        c.add("validated", NetworkCallbacks.Kind.LISTEN);
        String connecting = WIFI.replace("internet", "local");
        c.update(nets(connecting));
        got("default AVAILABLE 100", "unmetered+any AVAILABLE 100", "unmetered AVAILABLE 100",
                "broadcast CONNECTED 100");
        // Windows' internet check passed: a capability change, and no
        // broadcast; the listen for it hears that it is available.
        c.update(nets(WIFI));
        got("default CAPABILITIES 100", "unmetered CAPABILITIES 100",
                "unmetered+any CAPABILITIES 100", "validated AVAILABLE 100");
        // Metered now: what asked for an unmetered network loses it.
        String metered = WIFI.replace("unmetered", "metered");
        c.update(nets(metered));
        got("unmetered+any LOST 100", "unmetered LOST 100", "default CAPABILITIES 100",
                "validated CAPABILITIES 100");
        // Another address: link properties only.
        c.update(nets(metered.replace("1.7/24", "1.8/24")));
        got("default LINK 100", "validated LINK 100");
        c.linkChanged(r -> true);
        got("default LINK 100", "validated LINK 100");
        // Both, capabilities first, as onAvailable gives them.
        c.update(nets(WIFI));
        got("unmetered+any AVAILABLE 100", "default CAPABILITIES 100",
                "validated CAPABILITIES 100", "default LINK 100", "validated LINK 100",
                "unmetered AVAILABLE 100");
    }

    private static void handover() {
        NetworkCallbacks<String> c = callbacks();
        c.add("default", NetworkCallbacks.Kind.DEFAULT);
        c.add("any", NetworkCallbacks.Kind.LISTEN);
        c.add("wifi", NetworkCallbacks.Kind.REQUEST);
        c.update(nets(WIFI));
        sGot.clear();
        // A cable beside Wi-Fi: the default callback hears of the new
        // network only; the old one is lost to the others once it goes.
        c.update(nets(CABLE, WIFI));
        got("default AVAILABLE 101", "any AVAILABLE 101", "broadcast DISCONNECTED 100",
                "broadcast CONNECTED 101");
        c.update(nets(CABLE));
        got("any LOST 100", "wifi LOST 100");
        // The cable is pulled: lost first, then Wi-Fi.
        c.update(nets(WIFI.replace(" 100 ", " 104 ")));
        got("default LOST 101", "any LOST 101", "broadcast DISCONNECTED 101 none",
                "default AVAILABLE 104", "wifi AVAILABLE 104", "any AVAILABLE 104",
                "broadcast CONNECTED 104");
    }

    private static void vpn() {
        NetworkCallbacks<String> c = callbacks();
        c.add("default", NetworkCallbacks.Kind.DEFAULT);
        c.add("system", NetworkCallbacks.Kind.SYSTEM_DEFAULT);
        c.add("not_vpn", NetworkCallbacks.Kind.LISTEN);
        c.add("vpn", NetworkCallbacks.Kind.LISTEN);
        c.update(nets(WIFI));
        sGot.clear();
        c.update(nets(VPN, WIFI));
        got("default AVAILABLE 102", "vpn AVAILABLE 102", "broadcast CONNECTED 102");
        // What carries the VPN becomes metered, and so does the VPN.
        c.update(nets(VPN, WIFI.replace("unmetered", "metered")));
        got("default CAPABILITIES 102", "vpn CAPABILITIES 102", "system CAPABILITIES 100",
                "not_vpn CAPABILITIES 100");
        c.update(nets(WIFI.replace("unmetered", "metered")));
        got("default LOST 102", "vpn LOST 102", "broadcast DISCONNECTED 102",
                "default AVAILABLE 100");
        // A VPN whose carrier is not known is the only network.
        c.update(nets());
        sGot.clear();
        c.update(nets(VPN));
        got("default AVAILABLE 102", "system AVAILABLE 102", "vpn AVAILABLE 102",
                "broadcast CONNECTED 102");
        c.update(nets());
        got("default LOST 102", "system LOST 102", "vpn LOST 102",
                "broadcast DISCONNECTED 102 none");
    }

    /** A sink that removes a dead app's request does not disturb the rest. */
    private static void removedMeanwhile() {
        List<String> got = new ArrayList<>();
        NetworkCallbacks<?>[] self = new NetworkCallbacks<?>[1];
        NetworkCallbacks<String> c = new NetworkCallbacks<>((r, n) -> true,
                new NetworkCallbacks.Sink<String>() {
                    @Override
                    @SuppressWarnings("unchecked")
                    public void callback(String r, NetworkCallbacks.What what, NetworkState n) {
                        got.add(r);
                        if (r.equals("dead")) {
                            ((NetworkCallbacks<String>) self[0]).remove(r);
                        }
                    }

                    @Override
                    public void legacy(NetworkState n, boolean connected, boolean none) {
                    }
                });
        self[0] = c;
        c.add("dead", NetworkCallbacks.Kind.REQUEST);
        c.add("alive", NetworkCallbacks.Kind.LISTEN);
        c.update(nets(WIFI));
        c.update(nets());
        check(got.equals(List.of("dead", "alive", "alive")) && c.size() == 1, got);
    }

    public static void main(String[] args) {
        lines();
        others();
        comesAndGoes();
        properties();
        handover();
        vpn();
        removedMeanwhile();
        System.out.println("NetworkCallbacksTest passed");
    }
}
