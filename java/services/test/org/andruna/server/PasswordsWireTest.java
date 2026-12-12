package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;

/**
 * Host test of {@link PasswordsWire} against andruna-ipc's golden bytes
 * (crates/andruna-ipc/tests/golden/v1-passwords-broker.txt): the requests
 * Java writes are the bytes Rust wrote, and the responses decode with the
 * fields Rust put in. The password is made up. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class PasswordsWireTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void refused(byte[] b, String what) {
        try {
            PasswordsWire.decodeResponse(b);
            check(false, what);
        } catch (PasswordsWire.DecodeException expected) {
            // Refused.
        }
    }

    public static void main(String[] args) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            if (line.isBlank() || line.startsWith("#")) {
                continue;
            }
            String[] w = line.trim().split(" ");
            g.put(w[0], hex.parseHex(w[1]));
        }
        byte[] user = "user@example.org".getBytes(StandardCharsets.UTF_8);
        byte[] password = "made-up סוד".getBytes(StandardCharsets.UTF_8);
        check(Arrays.equals(g.get("request.state"), PasswordsWire.state()), "request.state");
        check(Arrays.equals(g.get("request.offer"),
                PasswordsWire.offer(7, 24, -3, 424, 109, true)), "request.offer");
        check(Arrays.equals(g.get("request.place"), PasswordsWire.place(7, 24, -3, 424, 109)),
                "request.place");
        check(Arrays.equals(g.get("request.withdraw"), PasswordsWire.withdraw(7)),
                "request.withdraw");
        check(Arrays.equals(g.get("request.save"), PasswordsWire.save(user, password)),
                "request.save");

        PasswordsWire.Response r = PasswordsWire.decodeResponse(g.get("response.done"));
        check(r.kind == PasswordsWire.DONE, "response.done");
        r = PasswordsWire.decodeResponse(g.get("response.state"));
        check(r.kind == PasswordsWire.STATE_REPLY && r.enabled && !r.maySave && r.count == 2,
                "response.state");
        r = PasswordsWire.decodeResponse(g.get("response.filled"));
        check(r.kind == PasswordsWire.FILLED && Arrays.equals(r.user, user)
                && Arrays.equals(r.password, password), "response.filled");
        r.wipe();
        check(Arrays.equals(r.password, new byte[password.length]), "wiped");
        r = PasswordsWire.decodeResponse(g.get("response.closed"));
        check(r.kind == PasswordsWire.CLOSED && r.byUser, "response.closed");
        r = PasswordsWire.decodeResponse(g.get("response.not_shown"));
        check(r.kind == PasswordsWire.NOT_SHOWN, "response.not_shown");

        byte[] filled = g.get("response.filled");
        refused(Arrays.copyOf(filled, filled.length - 1), "a truncated response is refused");
        refused(Arrays.copyOf(filled, filled.length + 1), "trailing bytes are refused");
        refused(new byte[] {0x7F}, "an unknown response is refused");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("PasswordsWireTest: ok");
    }
}
