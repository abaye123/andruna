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

    private static int sSeen = 15;

    private static void request(Map<String, byte[]> g, String name, byte[] ours) {
        sSeen++;
        check(Arrays.equals(g.get("request." + name), ours), "request." + name);
    }

    private static AccountWire.Response response(Map<String, byte[]> g, String name, int kind)
            throws Exception {
        sSeen++;
        AccountWire.Response r = AccountWire.decodeResponse(g.get("response." + name));
        check(r.kind == kind, "response." + name);
        return r;
    }

    /** The requests about the accounts of apps (ADR 0245). */
    private static void appRequests(Map<String, byte[]> g) {
        String type = "org.example.account";
        AccountWire.Account a = new AccountWire.Account("dana", type);
        String pkg = "com.example.notes";
        request(g, "authenticators", AccountWire.plain(AccountWire.AUTHENTICATORS));
        request(g, "begin", AccountWire.begin(AccountWire.GET_AUTH_TOKEN, type, "dana", "read"));
        request(g, "begin_add", AccountWire.begin(AccountWire.ADD_ACCOUNT, type, null, ""));
        request(g, "visibility", AccountWire.visibility(a, pkg));
        request(g, "set_visibility", AccountWire.setVisibility(a, pkg, 2));
        request(g, "packages", AccountWire.about(AccountWire.PACKAGES, a));
        request(g, "accounts_for", AccountWire.accountsFor(pkg, type));
        request(g, "accounts_for_all", AccountWire.accountsFor(pkg, null));
        request(g, "add_visible", AccountWire.addVisible(a, b("made-up"), List.of("id"),
                List.of(b("7")), List.of(pkg, "com.example.other"), List.of(1, 3)));
        request(g, "rename", AccountWire.rename(a, "noa"));
        request(g, "previous_name", AccountWire.about(AccountWire.PREVIOUS_NAME, a));
        request(g, "grant", AccountWire.grant(a, "read"));
        request(g, "take_removed", AccountWire.plain(AccountWire.TAKE_REMOVED));
        request(g, "sync_state", AccountWire.plain(AccountWire.SYNC_STATE));
        request(g, "set_sync_state", AccountWire.setSyncState(b("state")));
        request(g, "sync_adapters", AccountWire.plain(AccountWire.SYNC_ADAPTERS));
    }

    private static void appResponses(Map<String, byte[]> g) throws Exception {
        AccountWire.Account dana = new AccountWire.Account("dana", "org.example.account");
        String pkg = "com.example.notes";
        AccountWire.Authenticator a = response(g, "authenticators",
                AccountWire.AUTHENTICATOR_LIST).authenticators.get(0);
        check(a.type.equals("org.example.account") && a.packageName.equals(pkg)
                && a.label == 0x7f010001 && a.icon == 0x7f020002 && a.smallIcon == 3
                && a.preferences == 4 && a.customTokens, "the authenticator's fields");
        AccountWire.Session s = response(g, "session", AccountWire.SESSION).session;
        check(s.packageName.equals(pkg) && s.uid == 10123
                && s.service.equals("com.example.notes.Auth") && !s.customTokens && s.granted,
                "the session's fields");
        check(response(g, "number", AccountWire.NUMBER).number == 4, "the number");
        AccountWire.Response r = response(g, "packages", AccountWire.PACKAGE_LIST);
        check(r.packages.equals(List.of(pkg, "a.b")) && r.numbers.equals(List.of(1, 3)),
                "the packages");
        r = response(g, "visibilities", AccountWire.VISIBILITIES);
        check(r.accounts.equals(List.of(dana)) && r.numbers.equals(List.of(2)),
                "the visibilities");
        r = response(g, "removed", AccountWire.REMOVED);
        check(r.accounts.equals(List.of(dana)) && r.packages.equals(List.of(pkg)),
                "the removed accounts");
        check(Arrays.equals(response(g, "state", AccountWire.STATE).value, b("state")),
                "the state");
        AccountWire.SyncAdapter y = response(g, "sync_adapters",
                AccountWire.SYNC_ADAPTER_LIST).syncAdapters.get(0);
        check(y.packageName.equals(pkg) && y.uid == 10123
                && y.service.equals("com.example.notes.Sync")
                && y.type.equals("org.example.account")
                && y.authority.equals("com.example.data") && y.userVisible
                && !y.supportsUploading && y.allowParallel && !y.alwaysSyncable
                && y.settingsActivity.equals("com.example.Settings"), "the sync adapter's fields");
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

        appRequests(g);
        appResponses(g);

        // Of every response with a body, each part of it is refused.
        for (Map.Entry<String, byte[]> e : g.entrySet()) {
            if (!e.getKey().startsWith("response.")) {
                continue;
            }
            for (int n = 0; n < e.getValue().length; n++) {
                try {
                    AccountWire.decodeResponse(Arrays.copyOf(e.getValue(), n));
                    check(false, "a truncated " + e.getKey() + " is refused");
                } catch (AccountWire.DecodeException expected) {
                    // Refused.
                }
            }
        }
        check(sSeen == g.size(), "every golden line is looked at: " + sSeen + " of " + g.size());
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("AccountWireTest: ok");
    }
}
