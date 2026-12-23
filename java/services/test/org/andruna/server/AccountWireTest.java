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
 * Host test of {@link AccountWire} against andruna-ipc's golden account
 * bytes (crates/andruna-ipc/tests/golden/v1-account.txt): the requests Java
 * writes are the bytes Rust wrote, and the responses decode with the fields
 * Rust put in. The tokens are made up. Run by {@code python
 * java/services/build.py --test}; exits 1 on a failure.
 */
public final class AccountWireTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static byte[] b(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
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
        AccountWire.Account a = new AccountWire.Account("user@example.org", "com.google");
        String type = "oauth2:email";
        String pkg = "com.example.notes";
        check(Arrays.equals(g.get("request.list"), AccountWire.list()), "request.list");
        check(Arrays.equals(g.get("request.add"), AccountWire.add(a, b("aas_et/MADE-UP"),
                List.of("GoogleUserId"), List.of(b("made-up-id")))), "request.add");
        check(Arrays.equals(g.get("request.remove"), AccountWire.remove(a)), "request.remove");
        check(Arrays.equals(g.get("request.get"), AccountWire.get(a, "")), "request.get");
        check(Arrays.equals(g.get("request.set"), AccountWire.set(a, "services", b("made-up"))),
                "request.set");
        check(Arrays.equals(g.get("request.set_none"), AccountWire.set(a, "services", null)),
                "request.set_none");
        check(Arrays.equals(g.get("request.token"), AccountWire.token(a, type, pkg)),
                "request.token");
        check(Arrays.equals(g.get("request.set_token"),
                AccountWire.setToken(a, type, pkg, b("ya29.MADE-UP"))), "request.set_token");
        check(Arrays.equals(g.get("request.invalidate"),
                AccountWire.invalidate("com.google", b("ya29.MADE-UP"))), "request.invalidate");

        check(Arrays.equals(g.get("request.choose"), AccountWire.choose(true, List.of(a), true,
                List.of("com.google", "com.example"))), "request.choose");
        check(Arrays.equals(g.get("request.choose_any"),
                AccountWire.choose(false, List.of(), false, List.of())), "request.choose_any");

        AccountWire.Response r = AccountWire.decodeResponse(g.get("response.done"));
        check(r.kind == AccountWire.DONE, "response.done");
        r = AccountWire.decodeResponse(g.get("response.accounts"));
        check(r.kind == AccountWire.ACCOUNTS && r.accounts.size() == 1
                && r.accounts.get(0).name.equals("user@example.org")
                && r.accounts.get(0).type.equals("com.google"), "response.accounts");
        r = AccountWire.decodeResponse(g.get("response.value"));
        check(r.kind == AccountWire.VALUE && Arrays.equals(r.value, b("ya29.MADE-UP")),
                "response.value");
        r = AccountWire.decodeResponse(g.get("response.value_none"));
        check(r.kind == AccountWire.VALUE && r.value == null, "response.value_none");

        byte[] cut = g.get("response.accounts");
        try {
            AccountWire.decodeResponse(Arrays.copyOf(cut, cut.length - 1));
            check(false, "a truncated response is refused");
        } catch (AccountWire.DecodeException expected) {
            // Refused.
        }
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("AccountWireTest: ok");
    }
}
