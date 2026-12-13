package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link NsdWire} against andruna-nsd's golden messages
 * (crates/andruna-nsd/tests/golden/v1-nsd.txt): the requests Java writes
 * are the bytes Rust wrote, and the responses and events decode with the
 * fields Rust put in. Run by {@code python java/services/build.py --test};
 * exits 1 on a failure.
 */
public final class NsdWireTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            if (line.isBlank()) {
                continue;
            }
            String[] w = line.trim().split(" ");
            g.put(w[0], w.length > 1 ? hex.parseHex(w[1]) : new byte[0]);
        }
        check(Arrays.equals(g.get("request.browse"),
                NsdWire.browse(7, "_ipp._tcp,_universal", 0)), "request.browse");
        check(Arrays.equals(g.get("request.stop_browse"), NsdWire.stopBrowse(7)),
                "request.stop_browse");
        check(Arrays.equals(g.get("request.resolve"),
                NsdWire.resolve(9, "מדפסת.2", "_ipp._tcp", 12)), "request.resolve");
        check(Arrays.equals(g.get("request.stop_resolve"), NsdWire.stopResolve(9)),
                "request.stop_resolve");
        check(Arrays.equals(g.get("request.register"),
                NsdWire.register(3, "Chat", "_nsdchat._tcp", 4242, List.of(
                        new NsdWire.Attribute("v", new byte[] {'1'}),
                        new NsdWire.Attribute("flag", null)))), "request.register");
        check(Arrays.equals(g.get("request.unregister"), NsdWire.unregister(3)),
                "request.unregister");

        NsdWire.Response r = NsdWire.decodeResponse(NsdWire.OP_RESOLVE, g.get("response.status"));
        check(r.status == -NsdWire.EINVAL && r.info == null, "response.status");
        r = NsdWire.decodeResponse(NsdWire.OP_BROWSE, g.get("response.ok"));
        check(r.status == 0, "response.ok");
        r = NsdWire.decodeResponse(NsdWire.OP_RESOLVE, g.get("response.resolved"));
        NsdWire.Info i = r.info;
        check(r.status == 0 && i.name.equals("מדפסת.2") && i.serviceType.equals("_ipp._tcp")
                && i.host.equals("printer.local") && i.port == 631 && i.iface == 12
                && i.addresses.size() == 2
                && Arrays.equals(i.addresses.get(0).bytes, new byte[] {(byte) 192, (byte) 168, 1, 20})
                && i.addresses.get(0).scope == 0
                && i.addresses.get(1).bytes.length == 16 && i.addresses.get(1).scope == 12
                && i.attributes.size() == 2 && i.attributes.get(0).key.equals("rp")
                && new String(i.attributes.get(0).value, StandardCharsets.UTF_8).equals("ipp/print")
                && i.attributes.get(1).key.equals("color") && i.attributes.get(1).value == null,
                "response.resolved");
        r = NsdWire.decodeResponse(NsdWire.OP_REGISTER, g.get("response.registered"));
        check(r.status == 0 && "Chat(1)".equals(r.name), "response.registered");

        NsdWire.Event e = NsdWire.decodeEvent(g.get("event.found"));
        check(e.kind == NsdWire.EV_FOUND && e.id == 7 && e.name.equals("Office")
                && e.serviceType.equals("_ipp._tcp") && e.iface == 12, "event.found");
        e = NsdWire.decodeEvent(g.get("event.lost"));
        check(e.kind == NsdWire.EV_LOST && e.iface == 0, "event.lost");

        boolean refused = false;
        try {
            NsdWire.decodeEvent(new byte[] {9, 0, 0, 0, 0});
        } catch (NsdWire.MalformedException ex) {
            refused = true;
        }
        check(refused, "a malformed event is refused");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("NsdWireTest: ok");
    }
}
