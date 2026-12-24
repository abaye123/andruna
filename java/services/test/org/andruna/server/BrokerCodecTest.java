package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HexFormat;
import java.util.List;

/**
 * Host test of {@link BrokerCodec} against the Rust side's golden parts
 * (crates/andruna-ipc/tests/golden/v1-broker.txt): each part is decoded
 * and written again byte for byte. Run by {@code python
 * java/services/build.py --test} with the host JDK; exits 1 on a failure.
 */
public final class BrokerCodecTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    public static void main(String[] args) throws Exception {
        Path golden = Path.of(args[0]);
        HexFormat hex = HexFormat.of();
        int n = 0;
        for (String line : Files.readAllLines(golden, StandardCharsets.UTF_8)) {
            if (line.isBlank() || line.startsWith("#")) {
                continue;
            }
            String[] w = line.trim().split(" ");
            String name = w[0];
            long seq = Long.parseLong(w[1]);
            byte[] part = hex.parseHex(w[2]);
            BrokerCodec.Message m = new BrokerCodec.Assembler().push(part, part.length);
            check(m != null && m.seq == seq, name + ": decoded with seq " + seq);
            List<byte[]> again = BrokerCodec.parts(m.kind, seq, BrokerCodec.body(m));
            check(again.size() == 1 && hex.formatHex(again.get(0)).equals(w[2]),
                    name + ": written again as " + hex.formatHex(again.get(0)));
            n++;
            if (name.equals("reply.clip")) {
                BrokerCodec.Clip c = m.clip;
                check(c.label.equals("קישור") && c.sensitive
                        && c.timestampMs == 1_795_000_000_000L
                        && c.items.get(0).text.equals("שלום world")
                        && c.items.get(1).image.bytes.length == 4, name + ": fields");
            }
            if (name.equals("reply.handle")) {
                check(m.handle == 0x1A4 && m.size == 12, name + ": fields");
            }
            if (name.equals("reply.docs")) {
                check(m.docs.size() == 2 && m.docs.get(1).lastModifiedMs == -1
                        && m.docs.get(1).mimeType.equals(BrokerCodec.MIME_DIR), name + ": fields");
            }
            if (name.equals("notice.location_changed")) {
                check(m.kind == BrokerCodec.LOCATION_CHANGED
                        && m.name.equals("com.example.maps"), name + ": fields");
            }
            if (name.equals("call.drag_accept")) {
                check(m.kind == BrokerCodec.DRAG_ACCEPT && m.drag == 0x1_0000_0002L && m.flag,
                        name + ": fields");
            }
            if (name.equals("call.drag_start")) {
                check(m.kind == BrokerCodec.DRAG_START
                        && m.process.equals("com.example.notes:mail") && m.drag == BrokerCodec.OWN_DRAG + 1
                        && m.device == 4 && m.pointer == 1 && m.shadow == 9 && m.x == -3
                        && m.y == 40 && m.perMille == 707, name + ": fields");
            }
            if (name.equals("reply.drag_started")) {
                check(m.kind == BrokerCodec.DRAG_STARTED && m.flag && m.x == -1 && m.y == 640,
                        name + ": fields");
            }
            if (name.equals("reply.drag_not_started")) {
                check(m.kind == BrokerCodec.DRAG_STARTED && !m.flag, name + ": fields");
            }
            if (name.equals("notice.drag_enter")) {
                check(m.kind == BrokerCodec.DRAG && m.action == BrokerCodec.DRAG_ENTER
                        && m.name.equals("com.example.notes")
                        && m.process.equals("com.example.notes:mail") && m.x == -3 && m.y == 640
                        && m.clip.items.isEmpty() && m.clip.mimeTypes.size() == 1,
                        name + ": fields");
            }
            if (name.equals("notice.drag_drop")) {
                check(m.action == BrokerCodec.DRAG_DROP && m.x == 14 && m.y == 15
                        && m.clip.items.size() == 2, name + ": fields");
            }
            if (name.equals("notice.clip_changed")) {
                check(m.callers.size() == 2 && m.callers.get(1).uid == 10_050, name + ": fields");
            }
            if (name.equals("reply.location")) {
                BrokerCodec.Fix f = m.fix;
                check(m.enabled && m.gnss && !m.manual && f.latitudeE9 == 32_819_100_123L
                        && f.longitudeE9 == -34_998_300_456L && f.accuracyMm == 35_500
                        && f.altitudeMm == -12_250L && f.speedMmS == 1_250L
                        && f.bearingMdeg == null && f.source == BrokerCodec.SRC_WIFI
                        && !f.coarse, name + ": fields");
            }
            if (name.equals("call.location_current")) {
                check(m.locationMode == BrokerCodec.LOC_CURRENT && !m.satellite
                        && m.timeoutMs == 30_000, name + ": fields");
            }
            if (name.equals("call.uri_handoff")) {
                check(m.kind == BrokerCodec.URI_HANDOFF && m.flag
                        && m.uri.startsWith("mailto:a@example.org?"), name + ": fields");
            }
            if (name.equals("reply.uri_handler")) {
                check(m.kind == BrokerCodec.URI_HANDLER && m.name.equals("Google Chrome"),
                        name + ": fields");
            }
            if (name.equals("call.hello_verify")) {
                check(m.kind == BrokerCodec.HELLO_VERIFY && m.request == 7
                        && m.name.endsWith(" Notes") && m.challenge == 0x8877665544332211L
                        && m.caller.packageName.equals("com.example.notes"), name + ": fields");
            }
            if (name.equals("call.hello_cancel")) {
                check(m.kind == BrokerCodec.HELLO_CANCEL && m.request == 7, name + ": fields");
            }
            if (name.equals("reply.hello_state")) {
                check(m.kind == BrokerCodec.HELLO_STATE
                        && m.availability == BrokerCodec.HELLO_AVAILABLE
                        && m.sensors == (BrokerCodec.HELLO_FINGERPRINT | BrokerCodec.HELLO_FACE)
                        && m.enrolled == BrokerCodec.HELLO_FACE
                        && m.secureUserId == 0x1122334455667788L, name + ": fields");
            }
            if (name.equals("reply.hello_result")) {
                check(m.kind == BrokerCodec.HELLO_RESULT
                        && m.outcome == BrokerCodec.HELLO_RETRIES_EXHAUSTED, name + ": fields");
            }
            if (name.equals("call.passkey")) {
                check(m.kind == BrokerCodec.PASSKEY && m.request == 9 && m.flag
                        && m.name.equals("{\"challenge\":\"AAEC\"}"), name + ": fields");
            }
            if (name.equals("reply.passkey")) {
                check(m.kind == BrokerCodec.PASSKEY_REPLY && m.errorMessage.isEmpty()
                        && m.name.equals("{\"id\":\"AQ\"}"), name + ": fields");
            }
            if (name.equals("reply.passkey_error")) {
                check(m.errorMessage.equals("SecurityError") && m.name.isEmpty(),
                        name + ": fields");
            }
            if (name.equals("call.choose")) {
                check(m.kind == BrokerCodec.CHOOSE && m.targets.size() == 2
                        && m.targets.get(0).packageName.equals("com.example.maps")
                        && m.targets.get(1).label.equals("Maps")
                        && m.mode.equals("android.intent.action.VIEW geo:"), name + ": fields");
            }
            if (name.equals("reply.chosen")) {
                check(m.kind == BrokerCodec.CHOSEN && m.index == 1, name + ": fields");
            }
            if (name.equals("reply.chosen_none")) {
                check(m.index == -1, name + ": fields");
            }
            if (name.equals("call.download_start")) {
                check(m.kind == BrokerCodec.DOWNLOAD_START && m.downloadId == 12
                        && m.uri.equals("https://example.org/app.apk")
                        && m.headers.size() == 2 && m.headers.get(1).equals("X-Token: \u05d0")
                        && m.area == BrokerCodec.AREA_SHARED
                        && m.path.equals("Download/app.apk") && m.title.length() == 8
                        && m.visibility == 1
                        && m.mimeType.equals("application/vnd.android.package-archive")
                        && m.part.equals("Download/app-1.apk")
                        && m.bytes == 0x1_0000_0002L && m.total == 0x2_0000_0003L
                        && m.etag.equals("\"v1\"") && m.failed == 3,
                        name + ": fields");
            }
            if (name.equals("call.download_cancel")) {
                check(m.downloadId == 12 && m.status == 196, name + ": fields");
            }
            if (name.equals("call.download_open")) {
                check(m.area == BrokerCodec.AREA_CACHE && m.path.equals("app.apk")
                        && m.mode.equals("r"), name + ": fields");
            }
            if (name.equals("notice.download")) {
                check(m.kind == BrokerCodec.DOWNLOAD_EVENT && m.downloadId == 12
                        && m.name.equals("com.example.notes") && m.status == 404
                        && m.bytes == 0x1_0000_0001L && m.total == -1 && m.path.isEmpty()
                        && m.mimeType.equals("text/html")
                        && m.uri.equals("https://example.org/moved.apk")
                        && m.etag.equals("\"v2\"") && m.failed == 5 && m.retryAfter == 120,
                        name + ": fields");
            }
            if (name.equals("call.share_write")) {
                check(m.kind == BrokerCodec.SHARE_WRITE && m.request == 0x12345678L
                        && m.name.equals("holiday.png") && m.mimeType.equals("image/png"),
                        name + ": fields");
            }
            if (name.equals("call.share")) {
                check(m.kind == BrokerCodec.SHARE && m.request == 0x12345678L
                        && m.title.equals("\u05d0 subject") && m.message.equals("a shared word"),
                        name + ": fields");
            }
            if (name.equals("reply.share_result")) {
                check(m.kind == BrokerCodec.SHARE_RESULT && m.flag && m.name.equals("Mail"),
                        name + ": fields");
            }
            if (name.equals("call.install_write")) {
                check(m.kind == BrokerCodec.INSTALL_WRITE && m.request == 0x12345678L
                        && m.name.equals("base.apk") && m.offset == 0x1_0000_0002L
                        && m.length == 0x2_0000_0003L, name + ": fields");
            }
            if (name.equals("call.install_copy")) {
                check(m.kind == BrokerCodec.INSTALL_COPY && m.request == 0x12345678L
                        && m.path.equals("/sdcard/Download/a.apk"), name + ": fields");
            }
            if (name.equals("call.install_sync")) {
                check(m.kind == BrokerCodec.INSTALL_SYNC && m.caller.uid == 1000
                        && m.kept.size() == 2 && m.kept.get(0).session == 0x12345678
                        && m.kept.get(0).owner.uid == 10042 && m.kept.get(0).files
                        && m.kept.get(1).owner.packageName.equals("org.example.b")
                        && m.kept.get(1).session == 7 && !m.kept.get(1).files,
                        name + ": fields");
            }
            if (name.equals("reply.install_sessions")) {
                check(m.kind == BrokerCodec.INSTALL_SESSIONS
                        && m.sessions.equals(java.util.List.of(0x12345678, 7)),
                        name + ": fields");
            }
            if (name.equals("call.install_commit")) {
                check(m.kind == BrokerCodec.INSTALL_COMMIT && m.request == 0x12345678L && m.flag
                        && m.parts.size() == 2 && m.parts.get(0).session == 0x12345679
                        && m.parts.get(0).packageName.equals("org.example.notes")
                        && m.parts.get(0).inherit && m.parts.get(0).remove.equals(
                                java.util.List.of("config.de", "extra"))
                        && m.parts.get(1).session == 0x1234567a
                        && m.parts.get(1).packageName.isEmpty() && !m.parts.get(1).inherit
                        && m.parts.get(1).remove.isEmpty(), name + ": fields");
            }
            if (name.equals("call.uninstall")) {
                check(m.kind == BrokerCodec.UNINSTALL && m.name.equals("org.example.notes"),
                        name + ": fields");
            }
            if (name.equals("call.install_failed")) {
                check(m.kind == BrokerCodec.INSTALL_FAILED && m.status == 4
                        && m.name.equals("org.example.notes"), name + ": fields");
            }
            if (name.equals("reply.install_result")) {
                check(m.kind == BrokerCodec.INSTALL_RESULT && m.status == -25
                        && m.name.equals("org.example.notes")
                        && m.message.startsWith("INSTALL_FAILED_VERSION_DOWNGRADE")
                        && m.installed.isEmpty(), name + ": fields");
            }
            if (name.equals("reply.install_result_set")) {
                check(m.status == 1 && m.name.isEmpty() && m.installed.equals(
                        java.util.List.of("org.example.notes", "org.example.b")),
                        name + ": fields");
            }
            if (name.equals("reply.print_setup")) {
                BrokerCodec.PrintSetup p = m.print;
                check(p.printer.equals("Office") && p.width == 8270 && p.height == 11690
                        && p.left == 160 && p.bottom == 190 && p.dpi == 300
                        && p.pixelWidth == 2481 && p.pixelHeight == 3507 && p.color
                        && java.util.Arrays.equals(p.ranges, new int[] {0, 1, 4, 4}),
                        name + ": fields");
            }
            if (name.equals("reply.error")) {
                check(m.errorCode == BrokerCodec.E_DENIED, name + ": fields");
            }
        }
        check(n >= 25, "the golden file has every message (" + n + ")");

        // A long clip is split into parts of at most PART_BODY bytes and
        // joined again; a part of another message in between is refused.
        BrokerCodec.Message big = new BrokerCodec.Message();
        big.kind = BrokerCodec.CLIP;
        big.clip = new BrokerCodec.Clip();
        BrokerCodec.ClipItem it = new BrokerCodec.ClipItem();
        it.text = "א".repeat(100_000);
        big.clip.items.add(it);
        List<byte[]> parts = BrokerCodec.parts(big.kind, 3, BrokerCodec.body(big));
        check(parts.size() == 4, "100000 alefs in 4 parts (" + parts.size() + ")");
        BrokerCodec.Assembler a = new BrokerCodec.Assembler();
        BrokerCodec.Message got = null;
        for (byte[] p : parts) {
            check(p.length <= BrokerCodec.PART_HEADER + BrokerCodec.PART_BODY, "part size");
            got = a.push(p, p.length);
        }
        check(got != null && got.clip.items.get(0).text.equals(it.text), "joined");
        a = new BrokerCodec.Assembler();
        a.push(parts.get(0), parts.get(0).length);
        byte[] other = BrokerCodec.parts(BrokerCodec.DONE, 4, new byte[0]).get(0);
        try {
            a.push(other, other.length);
            check(false, "interleaved parts refused");
        } catch (BrokerCodec.DecodeException expected) {
        }
        // Truncated and trailing bytes.
        byte[] trunc = hex.parseHex("0100860301000000000500");
        try {
            new BrokerCodec.Assembler().push(trunc, trunc.length);
            check(false, "truncated docs refused");
        } catch (BrokerCodec.DecodeException expected) {
        }
        byte[] trailing = hex.parseHex("01008103010000000000");
        try {
            new BrokerCodec.Assembler().push(trailing, trailing.length);
            check(false, "trailing byte refused");
        } catch (BrokerCodec.DecodeException expected) {
        }

        System.out.println(sFailures == 0 ? "broker codec: " + n + " golden parts, all passed"
                : "broker codec: " + sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
