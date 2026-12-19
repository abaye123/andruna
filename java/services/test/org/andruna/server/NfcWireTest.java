package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;

/**
 * Host test of {@link NfcWire} against andruna-nfc's golden messages
 * (crates/andruna-nfc/tests/golden/v1-nfc.txt), and of {@link NfcRules}.
 * Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class NfcWireTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static final String A = "android.nfc.tech.NfcA";
    private static final String DEP = "android.nfc.tech.IsoDep";

    public static void main(String[] args) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            String[] w = line.trim().split(" ");
            if (w.length == 2) {
                g.put(w[0], hex.parseHex(w[1]));
            }
        }
        check(Arrays.equals(g.get("request.info"), NfcWire.info()), "request.info");
        check(Arrays.equals(g.get("request.poll"), NfcWire.poll(true, false)), "request.poll");
        check(Arrays.equals(g.get("request.transceive"), NfcWire.transceive(7, 1000,
                hex.parseHex("00a4040002f00100"))), "request.transceive");
        check(Arrays.equals(g.get("request.reset"), NfcWire.reset(7)), "request.reset");
        check(Arrays.equals(g.get("request.present"), NfcWire.present(7)), "request.present");

        NfcWire.Response r = NfcWire.decodeResponse(NfcWire.OP_TRANSCEIVE,
                g.get("response.status"));
        check(r.status == -NfcWire.ENODEV && r.data == null, "response.status");
        r = NfcWire.decodeResponse(NfcWire.OP_INFO, g.get("response.readers"));
        check(r.status == 0 && r.readers == 2, "response.readers");
        r = NfcWire.decodeResponse(NfcWire.OP_TRANSCEIVE, g.get("response.data"));
        check(r.status == 0 && Arrays.equals(r.data, hex.parseHex("6f009000")), "response.data");

        NfcWire.Event e = NfcWire.decodeEvent(g.get("event.readers"));
        check(e.kind == NfcWire.EV_READERS && e.readers == 1, "event.readers");
        e = NfcWire.decodeEvent(g.get("event.tag_a"));
        check(e.kind == NfcWire.EV_TAG && e.tag == 7 && e.cardKind == NfcWire.KIND_A && e.isoDep
                && Arrays.equals(e.uid, hex.parseHex("08112233"))
                && Arrays.equals(e.historical, hex.parseHex("80")), "event.tag_a");
        e = NfcWire.decodeEvent(g.get("event.tag_b"));
        check(e.cardKind == NfcWire.KIND_B && Arrays.equals(e.appData, hex.parseHex("05060708"))
                && Arrays.equals(e.protInfo, hex.parseHex("778181")), "event.tag_b");
        e = NfcWire.decodeEvent(g.get("event.removed"));
        check(e.kind == NfcWire.EV_REMOVED && e.tag == 7, "event.removed");
        for (byte[] bad : new byte[][] {{}, {9}, {NfcWire.EV_TAG, 0, 0, 0, 0, 1, 1, -1, -1, -1, 127},
                {NfcWire.EV_REMOVED, 0, 0, 0, 0, 0}}) {
            boolean refused = false;
            try {
                NfcWire.decodeEvent(bad);
            } catch (NfcWire.MalformedException ex) {
                refused = true;
            }
            check(refused, "refused " + hex.formatHex(bad));
        }

        check(Arrays.equals(NfcRules.techs(NfcWire.KIND_A, true),
                new int[] {NfcRules.ISO_DEP, NfcRules.NFC_A}), "techs of a type A card");
        check(Arrays.equals(NfcRules.techs(NfcWire.KIND_B, false),
                new int[] {NfcRules.NFC_B}), "techs of a type B storage card");
        check(NfcRules.techs(NfcWire.KIND_UNKNOWN, false).length == 0, "unknown type");
        check(NfcRules.readerWants(NfcRules.FLAG_READER_NFC_A, NfcWire.KIND_A), "A wants A");
        check(!NfcRules.readerWants(NfcRules.FLAG_READER_NFC_A, NfcWire.KIND_B), "A not B");
        check(!NfcRules.readerWants(0x80, NfcWire.KIND_A), "no technology flags");
        String[] tag = {DEP, A};
        check(NfcRules.techMatch(tag, new String[][] {{"x"}, {A, DEP}}), "second list");
        check(!NfcRules.techMatch(tag, new String[][] {{A, "x"}}), "a technology missing");
        check(!NfcRules.techMatch(tag, new String[][] {{}}), "an empty list");
        check(!NfcRules.techMatch(tag, null), "no lists");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("NfcWireTest: ok");
    }
}
