package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.UUID;

/**
 * Host test of {@link BluetoothWire} against andruna-bluetooth's golden
 * messages (crates/andruna-bluetooth/tests/golden/v1-bluetooth.txt): the
 * requests Java writes are the bytes Rust wrote, and the responses and
 * events decode with the fields Rust put in. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class BluetoothWireTest {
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
        check(Arrays.equals(g.get("request.info"), BluetoothWire.info()), "request.info");
        check(Arrays.equals(g.get("request.bonded"), BluetoothWire.bonded()), "request.bonded");
        check(Arrays.equals(g.get("request.scan"), BluetoothWire.scan(true)), "request.scan");
        check(Arrays.equals(g.get("request.connect"),
                BluetoothWire.connect(7, 0xccc0f25ddc73L, true)), "request.connect");
        check(Arrays.equals(g.get("request.disconnect"), BluetoothWire.disconnect(7)),
                "request.disconnect");
        check(Arrays.equals(g.get("request.discover"), BluetoothWire.discover(7)),
                "request.discover");
        check(Arrays.equals(g.get("request.read"), BluetoothWire.read(7, 13)), "request.read");
        check(Arrays.equals(g.get("request.write"),
                BluetoothWire.write(7, 15, true, new byte[] {1, 0})), "request.write");
        check(Arrays.equals(g.get("request.mtu"), BluetoothWire.mtu(7)), "request.mtu");

        BluetoothWire.Response r = BluetoothWire.decodeResponse(BluetoothWire.OP_INFO,
                g.get("response.status"));
        check(r.status == -19 && r.info == null, "response.status");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_INFO, g.get("response.info"));
        check(r.status == 0 && r.info.state == BluetoothWire.ON && r.info.lowEnergy
                && r.info.classic && r.info.maxAdvertisementLen == 200
                && r.info.name.equals("מחשב PC"), "response.info");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_BONDED, g.get("response.bonded"));
        check(r.bonded.size() == 1 && r.bonded.get(0).address == 0x4045da412088L
                && r.bonded.get(0).name.equals("MEGA 2") && !r.bonded.get(0).lowEnergy
                && r.bonded.get(0).classOfDevice == 0x1d0108 && r.bonded.get(0).connected
                && r.bonded.get(0).audio == (BluetoothWire.A2DP | BluetoothWire.A2DP_CONNECTED
                        | BluetoothWire.HEADSET),
                "response.bonded");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_DISCOVER, g.get("response.services"));
        check(r.services.size() == 1 && r.services.get(0).handle == 12
                && r.services.get(0).uuid.equals("0000180f-0000-1000-8000-00805f9b34fb")
                && r.services.get(0).characteristics.get(0).handle == 13
                && r.services.get(0).characteristics.get(0).properties == 0x12
                && r.services.get(0).characteristics.get(0).descriptors.get(0).handle == 15,
                "response.services");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_READ, g.get("response.read"));
        check(r.gattStatus == 0 && Arrays.equals(r.value, new byte[] {0x5a}), "response.read");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_WRITE, g.get("response.write"));
        check(r.gattStatus == 3, "response.write");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_MTU, g.get("response.mtu"));
        check(r.mtu == 247, "response.mtu");

        BluetoothWire.Event e = BluetoothWire.decodeEvent(g.get("event.advertisement"));
        check(e.kind == BluetoothWire.EV_ADVERTISEMENT && e.address == 0xfce252006640L
                && e.random && e.rssi == -88 && e.txPower == Short.MIN_VALUE && e.connectable
                && e.record.length == 7, "event.advertisement");
        e = BluetoothWire.decodeEvent(g.get("event.connection"));
        check(e.conn == 7 && e.connected, "event.connection");
        e = BluetoothWire.decodeEvent(g.get("event.value"));
        check(e.conn == 7 && e.handle == 13 && e.value[0] == 0x59, "event.value");
        e = BluetoothWire.decodeEvent(g.get("event.adapter"));
        check(e.state == BluetoothWire.OFF, "event.adapter");

        // Classic Bluetooth (ADR 0268).
        long device = 0x4045da412088L;
        UUID spp = UUID.fromString("00001101-0000-1000-8000-00805f9b34fb");
        check(Arrays.equals(g.get("request.discovery"), BluetoothWire.discovery(true)),
                "request.discovery");
        check(Arrays.equals(g.get("request.pair"), BluetoothWire.pair(device)), "request.pair");
        check(Arrays.equals(g.get("request.uuids"), BluetoothWire.uuids(device, true)),
                "request.uuids");
        check(Arrays.equals(g.get("request.socket_connect"),
                BluetoothWire.socketConnect(device, spp, 0, true)), "request.socket_connect");
        check(Arrays.equals(g.get("request.socket_listen"),
                BluetoothWire.socketListen(spp, 0, false, "Chat ש")), "request.socket_listen");
        // A long name is cut between characters.
        byte[] cut = BluetoothWire.socketListen(null, 3, true, "ש".repeat(200));
        check(cut.length == 1 + 16 + 1 + 1 + 2 + 254 && cut[17] == 3, "a long name");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_UUIDS, g.get("response.uuids"));
        check(r.uuids.size() == 2 && r.uuids.get(0).equals(spp), "response.uuids");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_UUIDS, new byte[4]);
        check(r.status == 0 && r.uuids == null, "an answer that follows");
        r = BluetoothWire.decodeResponse(BluetoothWire.OP_SOCKET_LISTEN,
                g.get("response.socket"));
        check(r.handle == 0x1a4, "response.socket");
        e = BluetoothWire.decodeEvent(g.get("event.found"));
        check(e.address == device && e.name.equals("Scale מ") && e.classOfDevice == 0x1f00
                && e.rssi == -61, "event.found");
        e = BluetoothWire.decodeEvent(g.get("event.discovery_done"));
        check(e.kind == BluetoothWire.EV_DISCOVERY_DONE, "event.discovery_done");
        e = BluetoothWire.decodeEvent(g.get("event.bond"));
        check(e.address == device && e.bonded, "event.bond");
        e = BluetoothWire.decodeEvent(g.get("event.uuids"));
        check(e.address == device && e.uuids.size() == 1 && e.uuids.get(0).equals(spp),
                "event.uuids");
        byte[] many = g.get("event.uuids").clone();
        many[9] = 9;
        boolean refused = false;
        try {
            BluetoothWire.decodeEvent(many);
        } catch (BluetoothWire.MalformedException expected) {
            refused = true;
        }
        check(refused, "more services than there are bytes");

        check(BluetoothWire.address(0xccc0f25ddc73L).equals("CC:C0:F2:5D:DC:73"), "address");
        check(BluetoothWire.parseAddress("cc:c0:f2:5d:dc:73") == 0xccc0f25ddc73L, "parse");
        check(BluetoothWire.parseAddress("cc:c0:f2:5d:dc") == -1, "parse short");

        // What apps get is 62 bytes, zeros after the data; a longer one as it is.
        byte[] name = {3, 9, 'M', 'x'};
        check(Arrays.equals(Arrays.copyOf(name, 62), BluetoothWire.scanRecord(name)),
                "a short scan record is padded");
        check(BluetoothWire.scanRecord(new byte[0]).length == 62, "an empty scan record");
        byte[] extended = new byte[100];
        extended[99] = 7;
        check(Arrays.equals(extended, BluetoothWire.scanRecord(extended)),
                "an extended scan record");
        System.out.println("bluetooth wire: " + g.size() + " golden messages, " + sFailures
                + " failures");
        if (sFailures > 0) {
            System.exit(1);
        }
    }
}
