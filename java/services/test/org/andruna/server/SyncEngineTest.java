package org.andruna.server;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

/** Host test of {@link SyncEngine}: what runs, when, for whom (ADR 0246). */
public final class SyncEngineTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static final String TYPE = "org.example";
    private static final AccountWire.Account DANA = new AccountWire.Account("dana", TYPE);
    private static final AccountWire.Account NOA = new AccountWire.Account("noa", TYPE);
    private static final AccountWire.Account OTHER = new AccountWire.Account("dana", "com.other");
    private static final SyncEngine.Conditions ON = new SyncEngine.Conditions(true, false, true);
    private static final SyncEngine.Conditions OFF = new SyncEngine.Conditions(false, false, true);
    private static final long WALL = 1_800_000_000_000L;

    private static AccountWire.SyncAdapter adapter(String pkg, int uid, String type,
            String authority) {
        AccountWire.SyncAdapter a = new AccountWire.SyncAdapter();
        a.packageName = pkg;
        a.uid = uid;
        a.service = pkg + "." + authority;
        a.type = type;
        a.authority = authority;
        a.supportsUploading = true;
        return a;
    }

    private static final AccountWire.SyncAdapter NOTES = adapter("notes", 1, TYPE, "notes");
    private static final AccountWire.SyncAdapter FILES = adapter("notes", 1, TYPE, "files");

    /** An engine with what it asked of its host. */
    private static final class Rig implements SyncEngine.Host {
        final List<SyncEngine.Run> started = new ArrayList<>();
        final List<SyncEngine.Run> cancelled = new ArrayList<>();
        int saves;
        int changed;
        long now;
        final SyncEngine e = new SyncEngine(this);

        @Override
        public void start(SyncEngine.Run run) {
            started.add(run);
        }

        @Override
        public void cancel(SyncEngine.Run run) {
            cancelled.add(run);
        }

        @Override
        public void save() {
            saves++;
        }

        @Override
        public void changed(int which) {
            changed |= which;
        }

        long wall() {
            return WALL + now;
        }

        void world(List<AccountWire.Account> accounts, List<AccountWire.SyncAdapter> adapters,
                Object... seen) {
            Map<Integer, Set<AccountWire.Account>> m = new HashMap<>();
            for (int i = 0; i < seen.length; i += 2) {
                Set<AccountWire.Account> s = new HashSet<>();
                for (Object o : (List<?>) seen[i + 1]) {
                    s.add((AccountWire.Account) o);
                }
                m.put((Integer) seen[i], s);
            }
            e.setWorld(new SyncEngine.World(new HashSet<>(accounts), adapters, m), now, wall());
        }

        /** The notes app with both accounts, whose adapters are set up. */
        Rig ready() {
            world(List.of(DANA, NOA), List.of(NOTES, FILES), 1, List.of(DANA, NOA));
            for (AccountWire.Account a : List.of(DANA, NOA)) {
                for (String s : List.of("notes", "files")) {
                    e.setSyncable(key(a, s), 1, now, wall());
                }
            }
            tick(OFF);
            e.cancel(null, null, null, List.of(DANA, NOA), wall());
            started.clear();
            changed = 0;
            return this;
        }

        long tick(SyncEngine.Conditions c) {
            return e.tick(now, wall(), c);
        }

        void request(AccountWire.Account a, String authority, Object... extras) {
            e.request(a, authority, extras(extras), List.of(DANA, NOA), now, wall());
        }

        SyncEngine.Run last() {
            return started.get(started.size() - 1);
        }

        void end(SyncEngine.Result r) {
            e.finished(last(), r, now, wall());
        }

        SyncEngine restarted() {
            Rig r = new Rig();
            try {
                r.e.decode(e.encode(now, wall()), 5, wall());
            } catch (IOException x) {
                throw new IllegalStateException(x);
            }
            return r.e;
        }
    }

    private static SyncEngine.Key key(AccountWire.Account a, String authority) {
        return new SyncEngine.Key(a, authority);
    }

    private static TreeMap<String, Object> extras(Object... kv) {
        TreeMap<String, Object> m = new TreeMap<>();
        for (int i = 0; i < kv.length; i += 2) {
            m.put((String) kv[i], kv[i + 1]);
        }
        return m;
    }

    private static SyncEngine.Result ok() {
        return new SyncEngine.Result();
    }

    private static SyncEngine.Result hard() {
        SyncEngine.Result r = new SyncEngine.Result();
        r.hardError = true;
        r.error = "authentication-error";
        return r;
    }

    private static void requests() {
        Rig r = new Rig().ready();
        r.request(DANA, "notes");
        r.tick(ON);
        check(r.started.isEmpty(), "not allowed by the settings: nothing runs");

        r.request(DANA, "notes", "force", true);
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        check(r.started.size() == 1 && r.last().op.key.equals(key(DANA, "notes")),
                "the same request twice runs once");
        check(r.e.active(DANA, "notes") && !r.e.active(NOA, "notes"), "active");
        r.request(NOA, "notes", "force", true);
        r.request(DANA, "files", "force", true);
        r.tick(ON);
        check(r.started.size() == 2 && r.last().op.key.equals(key(DANA, "files")),
                "one sync per adapter at a time, another adapter runs");
        r.e.finished(r.started.get(0), ok(), r.now, r.wall());
        r.e.finished(r.started.get(0), ok(), r.now, r.wall());
        check(r.e.of(key(DANA, "notes")).status.syncs == 1, "an end counts once");
        r.tick(ON);
        check(r.started.size() == 3 && r.last().op.key.equals(key(NOA, "notes")),
                "the other account's turn comes after it");
        check(!r.e.pending(NOA, "notes") && r.e.pending(DANA, "notes") == false, "none waits");
        check((r.changed & SyncEngine.CHANGED_STATUS) != 0
                && (r.changed & SyncEngine.CHANGED_ACTIVE) != 0
                && (r.changed & SyncEngine.CHANGED_PENDING) != 0, "the listeners hear");

        Rig all = new Rig().ready();
        all.request(null, null, "force", true);
        all.tick(ON);
        check(all.started.size() == 2, "all of them: one of each adapter first");
        all.e.finished(all.started.get(0), ok(), 0, WALL);
        all.e.finished(all.started.get(1), ok(), 0, WALL);
        all.tick(ON);
        check(all.started.size() == 4, "then the other account");

        Rig up = new Rig().ready();
        AccountWire.SyncAdapter down = adapter("notes", 1, TYPE, "notes");
        down.supportsUploading = false;
        up.world(List.of(DANA), List.of(down), 1, List.of(DANA));
        up.request(DANA, "notes", "force", true, "upload", true);
        up.tick(ON);
        check(up.started.isEmpty(), "no upload to an adapter that does not upload");
    }

    private static void settings() {
        Rig r = new Rig().ready();
        SyncEngine.Key k = key(DANA, "notes");
        check(!r.e.automatically(k), "off at first");
        r.e.setAutomatically(k, true, 0, WALL);
        r.tick(ON);
        check(r.started.size() == 1, "turning it on syncs");
        r.end(ok());
        r.request(DANA, "notes", "x", 1);
        r.e.setAutomatically(k, false, 0, WALL);
        r.tick(ON);
        check(r.started.size() == 1 && !r.e.pending(DANA, "notes"),
                "turned off before it ran: it does not run");
        r.e.setAutomatically(k, true, 0, WALL);
        r.e.setMaster(false, 0, WALL);
        r.tick(ON);
        check(r.started.size() == 1, "the main switch turns all off");
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        check(r.started.size() == 2, "but not what the user asks for");
        r.end(ok());
        r.e.setMaster(true, 0, WALL);
        r.tick(ON);
        check(r.started.size() == 3, "the main switch on syncs what is on, only");
        r.end(ok());
        r.e.setSyncable(k, 0, 0, WALL);
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        check(r.started.size() == 3 && r.e.isSyncable(k) == 0, "not syncable: never");
        check(r.e.isSyncable(key(DANA, "nothing")) == 0, "no adapter: not syncable");
        r.e.setAutomatically(key(DANA, "nothing"), true, 0, WALL);
        check(r.e.of(key(DANA, "nothing")) == null, "and nothing is kept for it");
    }

    private static void strangers() {
        // A stranger declares an adapter of the type: it runs for nothing.
        AccountWire.SyncAdapter stranger = adapter("stranger", 9, TYPE, "notes");
        Rig r = new Rig();
        r.world(List.of(DANA), List.of(stranger), 1, List.of(DANA));
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        check(r.started.isEmpty(), "an adapter that does not see the account never runs");
        r.world(List.of(DANA), List.of(stranger, NOTES), 1, List.of(DANA));
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        check(r.started.size() == 1 && r.last().adapter == NOTES,
                "nor does it take the place of the one that does");
        // The user takes the account back while it runs.
        r.world(List.of(DANA), List.of(stranger, NOTES), 1, List.of());
        check(r.cancelled.size() == 1 && !r.e.active(DANA, "notes"), "taken back: it stops");
        r.e.finished(r.last(), ok(), 0, WALL);
        check(r.e.of(key(DANA, "notes")) == null
                || r.e.of(key(DANA, "notes")).status.successMs == 0, "and is not heard");

        // The account goes, with everything about it.
        Rig g = new Rig().ready();
        g.e.setAutomatically(key(DANA, "notes"), true, 0, WALL);
        g.e.addPeriodic(key(DANA, "notes"), extras(), 3600, 0, 0);
        g.e.setAutomatically(key(NOA, "notes"), true, 0, WALL);
        g.world(List.of(NOA), List.of(NOTES, FILES), 1, List.of(NOA));
        check(g.e.of(key(DANA, "notes")) == null && g.e.automatically(key(NOA, "notes")),
                "an account that is gone leaves nothing, the other one stays");
        g.world(List.of(DANA, NOA), List.of(NOTES, FILES), 1, List.of(DANA, NOA));
        check(!g.e.automatically(key(DANA, "notes"))
                && g.e.periodic(key(DANA, "notes")).isEmpty(), "also when the name comes back");
        g.world(List.of(NOA), List.of(FILES), 1, List.of(NOA));
        check(g.e.of(key(NOA, "notes")) == null, "an adapter that is gone leaves nothing");
    }

    private static void cancels() {
        Rig r = new Rig().ready();
        r.request(DANA, "notes", "force", true);
        r.request(NOA, "notes", "force", true);
        r.request(DANA, "files", "force", true, "n", 1);
        r.tick(ON);
        r.request(DANA, "notes", "force", true, "n", 2);
        r.e.cancel(OTHER, null, null, List.of(), WALL);
        check(r.cancelled.isEmpty(), "a caller that sees no account cancels nothing");
        r.e.cancel(DANA, "notes", null, List.of(DANA, NOA), WALL);
        check(r.cancelled.size() == 1 && r.cancelled.get(0).op.key.equals(key(DANA, "notes"))
                && !r.e.pending(DANA, "notes") && r.e.pending(NOA, "notes")
                && r.e.active(DANA, "files"), "only that account and authority");
        r.e.cancel(DANA, "files", extras("n", 7), List.of(DANA), WALL);
        check(r.e.active(DANA, "files"), "only those extras");
        r.e.cancel(null, null, null, List.of(DANA, NOA), WALL);
        check(r.cancelled.size() == 2 && r.e.running().isEmpty() && !r.e.pending(NOA, "notes"),
                "all of them");
    }

    private static void conditions() {
        Rig r = new Rig().ready();
        r.request(DANA, "notes", "force", true);
        r.request(DANA, "files", "force", true, "allow_metered", true);
        r.tick(OFF);
        check(r.started.isEmpty() && r.e.pending(DANA, "notes"), "no network: it waits");
        r.tick(new SyncEngine.Conditions(true, true, true));
        check(r.started.size() == 1 && r.last().op.key.authority.equals("notes"),
                "a metered network is not for one that refuses it");
        r.tick(ON);
        check(r.started.size() == 2, "an unmetered one is");
        r.tick(OFF);
        check(r.cancelled.size() == 2 && r.e.pending(DANA, "notes")
                && r.e.pending(DANA, "files"), "the network goes: both wait again");
        r.now = 1;
        r.tick(ON);
        check(r.started.size() == 4, "and run when it is back, without back-off");

        Rig c = new Rig().ready();
        c.request(DANA, "notes", "force", true, "require_charging", true);
        long wake = c.tick(new SyncEngine.Conditions(true, false, false));
        check(c.started.isEmpty() && wake < Long.MAX_VALUE, "waits for power, and looks again");
        c.tick(ON);
        check(c.started.size() == 1, "runs on power");

        // Never more than the limit in all.
        List<AccountWire.SyncAdapter> many = new ArrayList<>();
        for (int i = 0; i < 7; i++) {
            many.add(adapter("app" + i, 1, TYPE, "a" + i));
        }
        Rig m = new Rig();
        m.world(List.of(DANA), many, 1, List.of(DANA));
        m.tick(ON);
        check(m.started.size() == SyncEngine.MAX_RUNNING, "at most four at once");
        m.end(ok());
        m.tick(ON);
        check(m.started.size() == SyncEngine.MAX_RUNNING + 1, "then the next");

        Rig x = new Rig().ready();
        x.request(DANA, "notes", "force", true);
        x.now = 1;
        x.request(NOA, "notes", "force", true, "expedited", true);
        x.tick(ON);
        check(x.last().op.key.account.equals(NOA), "an expedited one goes first");
    }

    private static void failures() {
        Rig r = new Rig().ready();
        SyncEngine.Key k = key(DANA, "notes");
        r.request(DANA, "notes", "force", true);
        r.tick(ON);
        r.end(SyncEngine.Result.unreachable());
        check(r.e.pending(DANA, "notes"), "a soft error is tried again");
        long wake = r.tick(ON);
        check(r.started.size() == 1 && wake == SyncEngine.FIRST_BACKOFF_MS, "after the back-off");
        long last = 0;
        for (int i = 0; i < 12; i++) {
            r.now = r.tick(ON);
            r.tick(ON);
            check(r.started.size() == i + 2, "try " + i);
            r.end(SyncEngine.Result.unreachable());
            long delay = r.e.of(k).backoffMs;
            check(delay == Math.min(SyncEngine.MAX_BACKOFF_MS, Math.max(60_000, last * 2)),
                    "twice as long, up to an hour: " + delay);
            last = delay;
        }
        int n = r.started.size();
        r.request(DANA, "notes", "force", true, "now", true);
        r.tick(ON);
        check(r.started.size() == n + 1, "the user does not wait for the back-off");
        r.end(ok());
        check(r.e.of(k).backoffMs == 0 && r.e.of(k).status.successMs == r.wall()
                && r.e.of(k).status.firstFailureMs == 0
                && "network-error".equals(r.e.of(k).status.failure), "success ends it");

        Rig h = new Rig().ready();
        h.request(DANA, "notes", "force", true);
        h.tick(ON);
        h.end(hard());
        check(!h.e.pending(DANA, "notes")
                && "authentication-error".equals(h.e.of(k).status.failure)
                && h.e.of(k).status.failures == 1, "a hard error is not tried again");

        Rig d = new Rig().ready();
        d.request(DANA, "notes", "force", true, "do_not_retry", true);
        d.tick(ON);
        d.end(SyncEngine.Result.unreachable());
        check(!d.e.pending(DANA, "notes"), "nor what asks for no retry");

        Rig u = new Rig().ready();
        u.request(DANA, "notes", "force", true, "upload", true);
        u.tick(ON);
        u.end(hard());
        u.now = u.tick(ON);
        u.tick(ON);
        check(u.started.size() == 2 && !u.last().op.is("upload"),
                "an upload that fails is a sync both ways");

        Rig w = new Rig().ready();
        w.request(DANA, "notes", "ignore_settings", true);
        w.tick(ON);
        SyncEngine.Result later = ok();
        later.delayUntilSec = WALL / 1000 + 600;
        w.end(later);
        w.request(DANA, "notes", "ignore_settings", true);
        check(w.tick(ON) == 600_000 && w.started.size() == 1, "not before the server said");

        Rig f = new Rig().ready();
        f.e.setAutomatically(k, true, 0, WALL);
        f.tick(ON);
        SyncEngine.Result full = ok();
        full.fullSync = true;
        f.end(full);
        f.tick(ON);
        check(f.started.size() == 2, "a full sync the adapter asks for");
    }

    private static void periodic() {
        Rig r = new Rig().ready();
        SyncEngine.Key k = key(DANA, "notes");
        r.e.addPeriodic(k, extras("a", 1), 1, 0, 0);
        check(r.e.periodic(k).get(0).periodSec == 900, "not more often than 15 minutes");
        r.e.addPeriodic(k, extras("a", 1), 3600, 100, 0);
        r.e.addPeriodic(k, extras("a", 1), 3600, 100, 0);
        check(r.e.periodic(k).size() == 1 && r.e.periodic(k).get(0).periodSec == 3600,
                "the same extras are one periodic sync");
        r.e.addPeriodic(k, extras("a", 2), 7200, 100, 0);
        r.now = r.tick(ON);
        r.tick(ON);
        check(r.started.isEmpty(), "off in the settings: nothing");
        r.e.setAutomatically(k, true, r.now, r.wall());
        r.tick(ON);
        r.end(ok());
        r.started.clear();
        // Asleep for a day: once, not once per period.
        r.now += 24 * 3600_000L;
        r.tick(ON);
        r.end(ok());
        r.tick(ON);
        r.end(ok());
        r.tick(ON);
        check(r.started.size() == 2, "each once after a long sleep: " + r.started.size());
        check(r.last().op.source == SyncEngine.SOURCE_PERIODIC, "as a periodic one");
        r.e.removePeriodic(k, extras("a", 9));
        check(r.e.periodic(k).size() == 2, "others stay");
        r.e.removePeriodic(k, extras("a", 1));
        check(r.e.periodic(k).size() == 1, "removed");
        for (int i = 0; i < 100; i++) {
            r.e.addPeriodic(k, extras("i", i), 3600, 0, 0);
        }
        check(r.e.periodic(k).size() == SyncEngine.MAX_PERIODIC, "bounded");
        r.e.addPeriodic(key(NOA, "notes"), extras("s", "x".repeat(SyncEngine.MAX_APP_BYTES)), 3600,
                0, 0);
        check(r.e.periodic(key(NOA, "notes")).isEmpty(), "bounded in size");
        for (int i = 0; i < 100; i++) {
            r.request(DANA, "files", "force", true, "i", i);
        }
        r.e.cancel(DANA, "files", extras("force", true, "ignore_backoff", true,
                "ignore_settings", true, "i", 0), List.of(DANA), WALL);
        check(r.e.pending(DANA, "files"), "several wait");
    }

    private static void firstSync() {
        Rig r = new Rig();
        AccountWire.SyncAdapter always = adapter("files", 2, TYPE, "files");
        always.alwaysSyncable = true;
        r.world(List.of(DANA), List.of(NOTES, always), 1, List.of(DANA), 2, List.of(DANA));
        r.tick(ON);
        check(r.started.size() == 2, "each new adapter is asked once");
        SyncEngine.Run first = r.started.get(0);
        SyncEngine.Run second = r.started.get(1);
        check(first.asks && first.op.is("initialize"), "with its first sync");
        Map<String, Object> x = r.e.ready(first, true, 0, WALL);
        check(x != null && x.get("initialize").equals(true), "when the account is ready");
        // The adapter says it is syncable.
        r.e.setSyncable(key(DANA, "notes"), 1, 0, WALL);
        r.e.finished(first, ok(), 0, WALL);
        check(r.e.ready(second, true, 0, WALL) == null
                && r.e.isSyncable(key(DANA, "files")) == 1 && !r.e.active(DANA, "files"),
                "one that is always syncable needs none");
        r.world(List.of(DANA), List.of(NOTES, always), 1, List.of(DANA), 2, List.of(DANA));
        r.tick(ON);
        check(r.started.size() == 2, "not again");

        Rig n = new Rig();
        n.world(List.of(DANA), List.of(NOTES), 1, List.of(DANA));
        n.tick(ON);
        check(n.e.ready(n.last(), false, 0, WALL) == null && n.e.running().isEmpty(),
                "an account that is not ready is not synced");
        n.world(List.of(DANA), List.of(NOTES), 1, List.of(DANA));
        n.tick(ON);
        check(n.started.size() == 1, "and not asked in a loop");
        n.request(DANA, "notes");
        n.tick(ON);
        check(n.started.size() == 2 && n.last().asks, "until an app asks");
    }

    private static void kept() throws Exception {
        Rig r = new Rig();
        Rig empty = new Rig();
        empty.e.decode(r.e.encode(0, WALL), 0, WALL);
        check(empty.e.master() && empty.e.running().isEmpty(), "nothing is kept as nothing");

        r.ready();
        SyncEngine.Key k = key(DANA, "notes");
        TreeMap<String, Object> every = extras("b", true, "i", 1, "l", 2L, "f", 1.5f, "d", 2.5,
                "s", "text", "a", NOA, "n", null);
        r.e.addPeriodic(k, every, 3600, 60, 0);
        r.e.setAutomatically(k, true, 0, WALL);
        r.tick(ON);
        SyncEngine.Result late = hard();
        late.delayUntilSec = WALL / 1000 + 5;
        r.end(late);
        r.e.setSyncable(key(NOA, "files"), 0, 0, WALL);
        r.request(NOA, "notes", "force", true);
        r.request(DANA, "files", "force", true);
        r.tick(new SyncEngine.Conditions(true, false, true));
        r.now = 1000;
        r.e.setMaster(false, r.now, r.wall());
        SyncEngine e = r.restarted();
        SyncEngine.Target t = e.of(k);
        check(!e.master() && t.automatically && t.syncable == 1
                && e.of(key(NOA, "files")).syncable == 0
                && t.status.failureMs == WALL && "authentication-error".equals(t.status.failure)
                && t.delayUntilMs == WALL + 5000, "the settings and the status");
        check(t.periodic.size() == 1 && t.periodic.get(0).extras.equals(every)
                && t.periodic.get(0).next == 3600_000 - 1000 + 5, "the periodic sync, on time");
        check(e.pending(NOA, "notes") && e.pending(DANA, "files"),
                "what waited, and what did not end");

        byte[] b = r.e.encode(0, WALL);
        for (int n = 0; n < b.length; n++) {
            Rig cut = new Rig();
            try {
                cut.e.decode(Arrays.copyOf(b, n), 0, WALL);
                check(false, "a cut state is refused at " + n);
            } catch (IOException expected) {
                check(cut.e.of(k) == null && cut.e.master(), "and nothing of it is taken");
            }
        }
    }

    /** What apps can leave: bytes, not characters, for an app and for all. */
    private static void bounds() throws Exception {
        Rig r = new Rig().ready();
        SyncEngine.Key k = key(DANA, "notes");
        String euros = "\u20ac".repeat(22_000);
        r.e.addPeriodic(k, extras("s", euros, "\u05d0", "\ud83d\ude00"), 3600, 0, 0);
        r.request(DANA, "notes", "force", true, "s", euros.substring(20_000));
        check(r.restarted().of(k).periodic.get(0).extras.equals(r.e.of(k).periodic.get(0).extras),
                "a string longer than writeUTF takes");
        check(r.restarted().pending(DANA, "notes"), "and a request beside it");

        // One app with many types and accounts, after it another one.
        List<AccountWire.Account> accounts = new ArrayList<>();
        List<AccountWire.SyncAdapter> adapters = new ArrayList<>();
        List<Object> seen = new ArrayList<>();
        for (int app = 10; app < 30; app++) {
            List<AccountWire.Account> own = new ArrayList<>();
            for (int i = 0; i < 20; i++) {
                AccountWire.Account a = new AccountWire.Account("dana", "type" + app + "." + i);
                own.add(a);
                adapters.add(adapter("app" + app, app, a.type, "x"));
            }
            accounts.addAll(own);
            seen.add(app);
            seen.add(own);
        }
        Rig many = new Rig();
        many.world(accounts, adapters, seen.toArray());
        for (int round = 0; round < 10; round++) {
            for (AccountWire.Account a : accounts.subList(0, 20)) {
                many.e.setSyncable(key(a, "x"), 1, 0, WALL);
                many.e.addPeriodic(key(a, "x"), extras("s", round + "\u20ac".repeat(3000)), 3600,
                        0, 0);
            }
        }
        check(many.e.encode(0, WALL).length <= 2 * SyncEngine.MAX_APP_BYTES,
                "an app has its share, over all its types");
        SyncEngine.Key other = key(accounts.get(20), "x");
        many.e.addPeriodic(other, extras("s", "y"), 3600, 0, 0);
        check(many.e.periodic(other).size() == 1, "another app has its own");
        for (int round = 0; round < 10; round++) {
            for (AccountWire.Account a : accounts) {
                many.e.addPeriodic(key(a, "x"), extras("s", round + "\u20ac".repeat(3000)), 3600,
                        0, 0);
            }
        }
        int all = many.e.encode(0, WALL).length;
        check(all > SyncEngine.MAX_BYTES / 2 && all <= SyncEngine.MAX_BYTES,
                "all fit what sysd takes: " + all);
    }

    public static void main(String[] args) throws Exception {
        bounds();
        requests();
        settings();
        strangers();
        cancels();
        conditions();
        failures();
        periodic();
        firstSync();
        kept();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("SyncEngineTest: ok");
    }
}
