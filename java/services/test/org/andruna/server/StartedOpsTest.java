package org.andruna.server;

import java.util.List;
import java.util.Objects;
import java.util.function.IntPredicate;

/** Host test of {@link StartedOps}; exits 1 on a failure. */
public final class StartedOpsTest {
    private static final int SERVER = 10100;
    private static final int MAPS = 10101;
    private static final int OTHER = 10102;
    private static final String MAPS_PKG = "com.example.maps";
    private static final int OP = 41;
    private static final IntPredicate LOCATION = op -> op == OP;

    private static int sFailures;

    private static void check(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + ", not " + want);
        }
    }

    private static StartedOps.Key<String> key(int starter, String token, int uid, String tag) {
        return new StartedOps.Key<>(starter, token, OP, uid,
                uid == MAPS ? MAPS_PKG : "com.example.u" + uid, tag);
    }

    private static List<String> served(StartedOps<String> o) {
        return List.copyOf(o.servedByOthers(LOCATION));
    }

    public static void main(String[] args) {
        StartedOps<String> o = new StartedOps<>();
        StartedOps.Key<String> k = key(SERVER, "server", MAPS, null);

        // As many finishes as starts end it.
        o.start(k, true, null);
        o.start(k, true, null);
        check(o.active(OP, MAPS, MAPS_PKG), true, "started");
        check(served(o), List.of(MAPS_PKG), "served by another uid");
        check(o.finish(k), true, "first finish");
        check(o.active(OP, MAPS, MAPS_PKG), true, "one start is left");
        check(o.finish(k), true, "second finish");
        check(o.active(OP, MAPS, MAPS_PKG), false, "finished");
        check(o.uses("server"), false, "the token is free");
        check(o.finish(k), false, "finished once too often");
        check(served(o), List.of(), "nobody is served");

        // Another op, uid, package or tag is another start.
        o.start(k, true, null);
        check(o.active(OP + 1, MAPS, MAPS_PKG), false, "another op");
        check(o.active(OP, OTHER, MAPS_PKG), false, "another uid");
        check(o.active(OP, MAPS, "com.example.u"), false, "another package");
        check(o.finish(key(SERVER, "server", MAPS, "tag")), false, "another tag");
        check(o.finish(key(SERVER, "server2", MAPS, null)), false, "another token");

        // The app itself cannot end it, not even with the starter's token.
        check(o.finish(key(MAPS, "server", MAPS, null)), false, "finish by the app");
        check(served(o), List.of(MAPS_PKG), "still served");
        check(o.servedByOthers(op -> op == OP + 1).size(), 0, "other ops do not count");

        // The death of the client ends all its starts, and only its own.
        o.start(k, true, null);
        o.start(key(OTHER, "other", OTHER, null), false, null);
        check(o.clientDied("server"), 1, "ops of the dead client");
        check(o.active(OP, MAPS, MAPS_PKG), false, "ended by the death");
        check(o.active(OP, OTHER, "com.example.u" + OTHER), true, "another client's");
        check(served(o), List.of(), "an app's own op is not served by others");
        o.clientDied("other");

        // A proxy without the right to start ops for others: in progress,
        // but nobody is served by it.
        StartedOps.Proxy proxy = new StartedOps.Proxy(OTHER, "com.example.proxy", null);
        o.start(key(OTHER, "other", MAPS, null), false, proxy);
        check(o.active(OP, MAPS, MAPS_PKG), true, "started by a proxy");
        check(served(o), List.of(), "an untrusted proxy");
        check(o.proxying(OP, proxy, MAPS, MAPS_PKG), true, "proxying");
        check(o.proxying(OP, new StartedOps.Proxy(OTHER, "com.example.proxy", "tag"), MAPS,
                MAPS_PKG), false, "another proxy");

        // A removed package.
        o.start(k, true, null);
        o.start(key(SERVER, "server", OTHER, null), true, null);
        check(o.forgetPackage(MAPS_PKG).size(), 2, "ops of the removed package");
        check(o.active(OP, MAPS, MAPS_PKG), false, "forgotten");
        check(o.uses("other"), false, "its proxy's token is free");
        check(o.uses("server"), true, "the token has another op");

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("StartedOpsTest: ok");
    }
}
