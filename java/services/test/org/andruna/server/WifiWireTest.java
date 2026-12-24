package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.BitSet;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link WifiWire} against andruna-wifi's golden messages
 * (crates/andruna-wifi/tests/golden/v1-wifi.txt), and of {@link WifiRules}.
 * Run by {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class WifiWireTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static byte[] mac(int last) {
        return new byte[] {2, 0, 0, 0, 0, (byte) last};
    }

    private static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    public static void main(String[] args) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            if (!line.isBlank()) {
                String[] w = line.trim().split(" ");
                g.put(w[0], w.length > 1 ? hex.parseHex(w[1]) : new byte[0]);
            }
        }
        wire(g);
        rules();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("WifiWireTest ok");
    }

    private static void wire(Map<String, byte[]> g) throws Exception {
        String[] plain = {"state", "connection", "scan", "results"};
        for (int i = 0; i < plain.length; i++) {
            check(Arrays.equals(g.get("request." + plain[i]), WifiWire.plain(i + 1)), plain[i]);
        }
        WifiWire.Join j = new WifiWire.Join();
        j.security = WifiWire.WPA2;
        j.key = "p<ss word";
        j.targets = List.of(new WifiWire.Target(utf8("מנורה"), List.of()),
                new WifiWire.Target(utf8("Lamp-1"), List.of(mac(1), mac(0xfe))));
        check(Arrays.equals(g.get("request.join"), WifiWire.join(7, j)), "request.join");
        j = new WifiWire.Join();
        j.hidden = true;
        j.shared = true;
        j.onlyIdle = true;
        j.targets = List.of(new WifiWire.Target(new byte[] {(byte) 0xff, 0}, List.of()));
        check(Arrays.equals(g.get("request.join_hidden"), WifiWire.join(-2, j)), "join_hidden");
        check(Arrays.equals(g.get("request.leave"), WifiWire.leave(7)), "request.leave");

        check(WifiWire.decodeResponse(WifiWire.OP_RESULTS, g.get("response.denied")).status
                == -WifiWire.EACCES, "response.denied");
        check(WifiWire.decodeResponse(WifiWire.OP_JOIN, g.get("response.done")).status == 0,
                "response.done");
        check(WifiWire.decodeResponse(WifiWire.OP_STATE, g.get("response.state")).state
                == WifiWire.ON, "response.state");
        check(WifiWire.decodeResponse(WifiWire.OP_CONNECTION, g.get("response.connection_none"))
                .current == null, "connection_none");
        WifiWire.Current c = WifiWire.decodeResponse(WifiWire.OP_CONNECTION,
                g.get("response.connection")).current;
        check(c.joined == 7 && Arrays.equals(c.ssid, utf8("Lamp-1"))
                && Arrays.equals(c.bssid, mac(1)) && c.rssi == -55 && c.frequency == 2412
                && c.rxKbps == 72200 && c.txKbps == 65000 && c.security == WifiWire.WPA2,
                "response.connection");
        check(WifiWire.decodeResponse(WifiWire.OP_RESULTS, g.get("response.results_none"))
                .heard.isEmpty(), "results_none");
        List<WifiWire.Heard> l = WifiWire.decodeResponse(WifiWire.OP_RESULTS,
                g.get("response.results")).heard;
        check(l.size() == 2 && l.get(0).capabilities.equals("[ESS]") && l.get(0).ageMs == 1200
                && l.get(1).ssid.length == 0 && l.get(1).elements.length == 3
                && l.get(1).frequency == 5180, "response.results");

        WifiWire.Event e = WifiWire.decodeEvent(g.get("event.unavailable"));
        check(e.kind == WifiWire.EV_UNAVAILABLE && e.id == 7 && e.reason == WifiWire.REFUSED,
                "event.unavailable");
        check(WifiWire.decodeEvent(g.get("event.joined")).id == 7, "event.joined");
        check(WifiWire.decodeEvent(g.get("event.lost")).kind == WifiWire.EV_LOST, "event.lost");
        check(WifiWire.decodeEvent(g.get("event.scanned")).ok, "event.scanned");
        check(WifiWire.decodeEvent(g.get("event.changed")).kind == WifiWire.EV_CHANGED,
                "event.changed");
        for (Map.Entry<String, byte[]> m : g.entrySet()) {
            if (!m.getKey().startsWith("event.")) {
                continue;
            }
            for (int n = 0; n < m.getValue().length; n++) {
                try {
                    WifiWire.decodeEvent(Arrays.copyOf(m.getValue(), n));
                    check(false, m.getKey() + " cut at " + n);
                } catch (WifiWire.MalformedException ex) {
                    // As it should be.
                }
            }
        }
    }

    private static WifiWire.Heard heard(String ssid, int n, int rssi) {
        WifiWire.Heard h = new WifiWire.Heard();
        h.ssid = utf8(ssid);
        h.bssid = mac(n);
        h.rssi = rssi;
        return h;
    }

    private static BitSet km(int... bits) {
        BitSet b = new BitSet();
        for (int i : bits) {
            b.set(i);
        }
        return b;
    }

    private static void rules() {
        // {target, fine, coarse} and what the app may know.
        check(!WifiRules.mayKnowNetworks(28, false, false), "nothing");
        check(WifiRules.mayKnowNetworks(28, false, true), "coarse, 28");
        check(!WifiRules.mayKnowNetworks(29, false, true), "coarse, 29");
        check(!WifiRules.mayKnowNetworks(36, false, true), "coarse, 36");
        check(WifiRules.mayKnowNetworks(36, true, false), "fine, 36");
        check(WifiRules.mayConfigure(28) && !WifiRules.mayConfigure(29), "configure");

        check(Arrays.equals(WifiRules.ssid("\"Lamp\""), utf8("Lamp")), "quoted");
        check(Arrays.equals(WifiRules.ssid("4c61"), utf8("La")), "hex");
        for (String s : new String[] {null, "", "\"\"", "Lamp", "4c6", "\"" + "x".repeat(33) + "\""}) {
            check(WifiRules.ssid(s) == null, "ssid " + s);
        }
        check(WifiRules.key("\"pass\"").equals("pass") && WifiRules.key("ab").equals("ab")
                && WifiRules.key(null).isEmpty() && WifiRules.key("\"").equals("\""), "key");

        check(WifiRules.security(km(1), "x", null) == WifiWire.WPA2, "psk");
        check(WifiRules.security(km(1, 8), "x", null) == WifiWire.WPA2, "psk and sae");
        check(WifiRules.security(km(8), "x", null) == WifiWire.WPA3, "sae");
        check(WifiRules.security(km(9), null, null) == WifiWire.OWE, "owe");
        check(WifiRules.security(km(0), null, new String[4]) == WifiWire.OPEN, "open");
        check(WifiRules.security(km(), null, null) == WifiWire.OPEN, "nothing set");
        check(WifiRules.security(km(), "x", null) == WifiWire.WPA2, "only a password");
        check(WifiRules.security(km(0), null, new String[] {"k"}) == -1, "wep");
        check(WifiRules.security(km(2, 3), null, null) == -1, "accounts");

        List<WifiWire.Heard> air = new ArrayList<>(List.of(heard("Lamp-1", 1, -70),
                heard("Home", 2, -40), heard("Lamp-2", 3, -50), heard("Lamp-1", 4, -45),
                heard("", 5, -30)));
        WifiWire.Heard bad = heard("", 6, -20);
        bad.ssid = new byte[] {(byte) 0xff};
        air.add(bad);
        List<WifiWire.Target> m = WifiRules.matches(air, s -> s.startsWith("Lamp"), null);
        check(m.size() == 2 && Arrays.equals(m.get(0).ssid, utf8("Lamp-1"))
                && m.get(0).bssids.isEmpty(), "matches, the strongest first");
        m = WifiRules.matches(air, s -> true, h -> h.bssid[5] == 1 || h.bssid[5] == 4);
        check(m.size() == 1 && m.get(0).bssids.size() == 2 && m.get(0).bssids.get(0)[5] == 4,
                "by access point");
        check(WifiRules.matches(air, s -> false, null).isEmpty(), "none");
        List<WifiWire.Heard> many = new ArrayList<>();
        for (int i = 0; i < 300; i++) {
            many.add(heard("n" + i, i, -50));
        }
        check(WifiRules.matches(many, s -> true, null).size() == WifiRules.MAX_TARGETS, "many");

        List<String> seen = new ArrayList<>();
        WifiRules.elements(new byte[] {0, 1, 65, (byte) 255, 2, 35, 9, (byte) 255, 0, 48, 9, 1},
                (id, ext, b) -> seen.add(id + ":" + ext + ":" + b.length));
        check(seen.equals(List.of("0:0:1", "255:35:1", "255:0:0")), "elements " + seen);
        check(WifiRules.mac(new byte[] {2, 0, (byte) 0xab, 0, 0, 15}).equals("02:00:ab:00:00:0f"),
                "mac");
    }
}
