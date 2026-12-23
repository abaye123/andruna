package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.SortedMap;
import java.util.TreeMap;

/**
 * Which sync of which account runs when (ADR 0246), with the rules of
 * Android's SyncManager: settings per account and authority, the first sync
 * of an adapter, periodic syncs, retries and back-off. One sync per adapter
 * runs at a time, {@link #MAX_RUNNING} in all.
 *
 * <p>Plain Java, for the host tests. Not thread safe: {@link SyncService}
 * holds its lock. Times are elapsed milliseconds; what is kept across runs is
 * in wall-clock time.
 */
final class SyncEngine {
    static final int VERSION = 1;
    private static final int MAGIC = 0x53594e43; // "SYNC"

    /** The most syncs at once, of all adapters. */
    static final int MAX_RUNNING = 4;
    /** JobInfo.getMinPeriodMillis: no periodic sync is more frequent. */
    static final long MIN_PERIOD_MS = 15 * 60_000;
    /** SyncManagerConstants. */
    static final long FIRST_BACKOFF_MS = 30_000;
    static final long MAX_BACKOFF_MS = 60 * 60_000;
    /** After "a sync is in progress" of the adapter. */
    static final long IN_PROGRESS_MS = 10_000;

    // Limits of what apps can leave here.
    static final int MAX_PERIODIC = 20;
    static final int MAX_QUEUED = 20;
    /** Accounts with an authority, of one account type. */
    static final int MAX_TARGETS = 200;
    /** The bytes kept for the syncs of one app's adapters. */
    static final int MAX_APP_BYTES = 128 * 1024;
    /** The bytes kept for all; sysd takes a state of 1 MiB. */
    static final int MAX_BYTES = 900 * 1024;
    /** More than what is kept of settings, a periodic sync or a request beside their strings. */
    private static final int FIXED_BYTES = 200;
    /** How soon to look again at a sync that waits for power. */
    private static final long POWER_POLL_MS = 60_000;

    // ContentResolver's extras.
    static final String EXPEDITED = "expedited";
    static final String REQUIRE_CHARGING = "require_charging";
    static final String IGNORE_SETTINGS = "ignore_settings";
    static final String IGNORE_BACKOFF = "ignore_backoff";
    static final String DO_NOT_RETRY = "do_not_retry";
    static final String MANUAL = "force";
    static final String UPLOAD = "upload";
    static final String DISALLOW_METERED = "allow_metered";
    static final String INITIALIZE = "initialize";

    // SyncStorageEngine's sources.
    static final int SOURCE_OTHER = 0;
    static final int SOURCE_LOCAL = 1;
    static final int SOURCE_POLL = 2;
    static final int SOURCE_USER = 3;
    static final int SOURCE_PERIODIC = 4;
    static final int SOURCE_FEED = 5;

    // ContentResolver's kinds of change.
    static final int CHANGED_SETTINGS = 1;
    static final int CHANGED_PENDING = 2;
    static final int CHANGED_ACTIVE = 4;
    static final int CHANGED_STATUS = 8;

    /** The accounts and adapters there are now. */
    static final class World {
        final Set<AccountWire.Account> accounts;
        final List<AccountWire.SyncAdapter> adapters;
        /** The accounts the app of an adapter sees, by its uid. */
        final Map<Integer, Set<AccountWire.Account>> seen;

        World(Set<AccountWire.Account> accounts, List<AccountWire.SyncAdapter> adapters,
                Map<Integer, Set<AccountWire.Account>> seen) {
            this.accounts = accounts;
            this.adapters = adapters;
            this.seen = seen;
        }
    }

    /** What the PC allows now. */
    static final class Conditions {
        final boolean network;
        final boolean metered;
        final boolean charging;

        Conditions(boolean network, boolean metered, boolean charging) {
            this.network = network;
            this.metered = metered;
            this.charging = charging;
        }
    }

    /** An account and an authority. */
    static final class Key {
        final AccountWire.Account account;
        final String authority;

        Key(AccountWire.Account account, String authority) {
            this.account = account;
            this.authority = authority;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof Key k && k.account.equals(account)
                    && k.authority.equals(authority);
        }

        @Override
        public int hashCode() {
            return account.hashCode() * 31 + authority.hashCode();
        }
    }

    /** A periodic sync; times in seconds, as the API gives them. */
    static final class Periodic {
        final TreeMap<String, Object> extras;
        long periodSec;
        long flexSec;
        /** When it is due. */
        long next;

        Periodic(TreeMap<String, Object> extras, long periodSec, long flexSec, long next) {
            this.extras = extras;
            this.periodSec = periodSec;
            this.flexSec = flexSec;
            this.next = next;
        }
    }

    /** SyncStatusInfo's times (wall clock) and counts. */
    static final class Status {
        long successMs;
        int successSource;
        long failureMs;
        int failureSource;
        /** ContentResolver.syncErrorToString, or null. */
        String failure;
        long firstFailureMs;
        int syncs;
        int failures;
        int cancels;
    }

    /** The settings of an account and authority. */
    static final class Target {
        final int id;
        /** 1 yes, 0 no, below 0 not known yet. */
        int syncable = -1;
        boolean automatically;
        final List<Periodic> periodic = new ArrayList<>();
        final Status status = new Status();
        /** The server asked for no sync until then (wall clock), or 0. */
        long delayUntilMs;
        long backoffUntil;
        long backoffMs;

        Target(int id) {
            this.id = id;
        }
    }

    /** A sync that waits, or runs. */
    static final class Op {
        final Key key;
        final TreeMap<String, Object> extras;
        final int source;
        long notBefore;

        Op(Key key, TreeMap<String, Object> extras, int source, long notBefore) {
            this.key = key;
            this.extras = extras;
            this.source = source;
            this.notBefore = notBefore;
        }

        boolean is(String extra) {
            return flag(extras, extra);
        }
    }

    /** A sync that runs. */
    static final class Run {
        final Op op;
        final AccountWire.SyncAdapter adapter;
        final long since;
        final long sinceWallMs;
        /** The adapter is asked first whether the account is ready. */
        final boolean asks;

        Run(Op op, AccountWire.SyncAdapter adapter, long since, long sinceWallMs, boolean asks) {
            this.op = op;
            this.adapter = adapter;
            this.since = since;
            this.sinceWallMs = sinceWallMs;
            this.asks = asks;
        }
    }

    /** What an adapter said at the end of a sync (SyncResult). */
    static final class Result {
        boolean hardError;
        boolean softError;
        boolean inProgress;
        boolean tooManyRetries;
        boolean someProgress;
        boolean fullSync;
        /** Seconds since 1970, or 0. */
        long delayUntilSec;
        /** The name of the error, or null. */
        String error;

        boolean failed() {
            return hardError || softError;
        }

        /** The adapter could not be reached, or was gone before the end. */
        static Result unreachable() {
            Result r = new Result();
            r.softError = true;
            r.error = "network-error";
            return r;
        }
    }

    /** What the service does for the engine. */
    interface Host {
        void start(Run run);

        /** Tells the adapter to stop; it is not heard any more. */
        void cancel(Run run);

        /** The kept state changed. */
        void save();

        void changed(int which);
    }

    private final Host mHost;
    private final Map<Key, Target> mTargets = new LinkedHashMap<>();
    private final List<Op> mQueue = new ArrayList<>();
    private final List<Run> mRunning = new ArrayList<>();
    private World mWorld = new World(Set.of(), List.of(), Map.of());
    /** The adapters that got the chance of a first sync since the start. */
    private final Set<Key> mIntroduced = new HashSet<>();
    private boolean mMaster = true;
    /** {@link #app}, as the world is now. */
    private final Map<Key, Integer> mApps = new HashMap<>();
    private int mIds;

    SyncEngine(Host host) {
        mHost = host;
    }

    static boolean flag(Map<String, Object> extras, String name) {
        return Boolean.TRUE.equals(extras.get(name));
    }

    // --- the world -------------------------------------------------------------

    /**
     * The accounts and adapters now. What belongs to an account that is gone,
     * or to an authority no app syncs any more, is forgotten: another app
     * that takes the name starts with nothing.
     */
    void setWorld(World world, long now, long wallMs) {
        mWorld = world;
        mApps.clear();
        boolean gone = mTargets.keySet().removeIf(
                k -> !world.accounts.contains(k.account) || !declared(k));
        mQueue.removeIf(o -> adapter(o.key) == null);
        mIntroduced.removeIf(k -> adapter(k) == null);
        for (Run r : new ArrayList<>(mRunning)) {
            AccountWire.SyncAdapter a = adapter(r.op.key);
            if (a == null || a.uid != r.adapter.uid || !a.service.equals(r.adapter.service)) {
                cancel(r, wallMs);
            }
        }
        if (gone) {
            mHost.save();
            mHost.changed(CHANGED_SETTINGS);
        }
        // An adapter that has not seen an account yet gets its first sync.
        for (AccountWire.Account a : world.accounts) {
            for (AccountWire.SyncAdapter s : world.adapters) {
                Key k = new Key(a, s.authority);
                if (s.type.equals(a.type) && adapter(k) == s && syncable(k) < 0
                        && mIntroduced.add(k)) {
                    request(k, new TreeMap<>(), SOURCE_POLL, now, wallMs);
                }
            }
        }
    }

    /** Whether an app has an adapter for {@code k}. */
    private boolean declared(Key k) {
        for (AccountWire.SyncAdapter a : mWorld.adapters) {
            if (a.type.equals(k.account.type) && a.authority.equals(k.authority)) {
                return true;
            }
        }
        return false;
    }

    /**
     * The adapter that syncs {@code k}: the first one whose app sees the
     * account. An app that does not see it is never told of it, whatever it
     * declares.
     */
    AccountWire.SyncAdapter adapter(Key k) {
        for (AccountWire.SyncAdapter a : mWorld.adapters) {
            if (a.type.equals(k.account.type) && a.authority.equals(k.authority)
                    && mWorld.seen.getOrDefault(a.uid, Set.of()).contains(k.account)) {
                return a;
            }
        }
        return null;
    }

    boolean knows(AccountWire.Account account) {
        return mWorld.accounts.contains(account);
    }

    List<AccountWire.SyncAdapter> adapters() {
        return mWorld.adapters;
    }

    /** The app whose adapter syncs {@code k}: what is kept for it counts as its. */
    private int app(Key k) {
        return mApps.computeIfAbsent(k, x -> {
            AccountWire.SyncAdapter a = adapter(x);
            for (AccountWire.SyncAdapter b : a != null ? List.of(a) : mWorld.adapters) {
                if (b.type.equals(x.account.type) && b.authority.equals(x.authority)) {
                    return b.uid;
                }
            }
            return -1;
        });
    }

    /**
     * Whether {@code extras} may be kept too for {@code k}: one app cannot
     * take the others' place, and sysd takes the whole state.
     */
    private boolean fits(Key k, Map<String, Object> extras) {
        long[] n = new long[2];
        int app = app(k);
        count(n, app, k, size(extras));
        for (Map.Entry<Key, Target> e : mTargets.entrySet()) {
            count(n, app, e.getKey(), 0);
            for (Periodic p : e.getValue().periodic) {
                count(n, app, e.getKey(), size(p.extras));
            }
        }
        for (Op o : mQueue) {
            count(n, app, o.key, size(o.extras));
        }
        for (Run r : mRunning) {
            count(n, app, r.op.key, size(r.op.extras));
        }
        return n[0] <= MAX_APP_BYTES && n[1] <= MAX_BYTES;
    }

    private void count(long[] n, int app, Key k, int extras) {
        int bytes = FIXED_BYTES + size(k.account.name) + size(k.account.type)
                + size(k.authority) + extras;
        n[0] += app(k) == app ? bytes : 0;
        n[1] += bytes;
    }

    /** The settings of {@code k}, made when it is new; null when there are too many. */
    private Target target(Key k) {
        Target t = mTargets.get(k);
        if (t == null && mWorld.accounts.contains(k.account) && declared(k)) {
            int n = 0;
            for (Key o : mTargets.keySet()) {
                n += o.account.type.equals(k.account.type) ? 1 : 0;
            }
            if (n < MAX_TARGETS && fits(k, Map.of())) {
                t = new Target(++mIds);
                mTargets.put(k, t);
            }
        }
        return t;
    }

    // --- settings --------------------------------------------------------------

    boolean master() {
        return mMaster;
    }

    void setMaster(boolean on, long now, long wallMs) {
        if (mMaster == on) {
            return;
        }
        mMaster = on;
        if (on) {
            for (Key k : new ArrayList<>(mTargets.keySet())) {
                request(k, new TreeMap<>(), SOURCE_POLL, now, wallMs);
            }
        }
        settingsChanged();
    }

    private void settingsChanged() {
        mHost.save();
        mHost.changed(CHANGED_SETTINGS);
    }

    boolean automatically(Key k) {
        Target t = mTargets.get(k);
        return t != null && t.automatically;
    }

    void setAutomatically(Key k, boolean on, long now, long wallMs) {
        Target t = target(k);
        if (t == null || t.automatically == on) {
            return;
        }
        t.automatically = on;
        if (on) {
            request(k, new TreeMap<>(), SOURCE_OTHER, now, wallMs);
        }
        settingsChanged();
    }

    /** ContentResolver.getIsSyncable: 0 without an adapter. */
    int isSyncable(Key k) {
        return declared(k) ? syncable(k) : 0;
    }

    private int syncable(Key k) {
        Target t = mTargets.get(k);
        return t != null ? t.syncable : -1;
    }

    void setSyncable(Key k, int syncable, long now, long wallMs) {
        int to = Integer.signum(syncable);
        Target t = target(k);
        if (t == null || t.syncable == to) {
            return;
        }
        t.syncable = to;
        if (to > 0) {
            request(k, new TreeMap<>(), SOURCE_OTHER, now, wallMs);
        }
        settingsChanged();
    }

    List<Periodic> periodic(Key k) {
        Target t = mTargets.get(k);
        return t != null ? Collections.unmodifiableList(t.periodic) : List.of();
    }

    /** Adds a periodic sync, or gives the one with the same extras another period. */
    void addPeriodic(Key k, TreeMap<String, Object> extras, long periodSec, long flexSec,
            long now) {
        Target t = target(k);
        if (t == null) {
            return;
        }
        long period = Math.max(periodSec, MIN_PERIOD_MS / 1000);
        long flex = Math.max(0, Math.min(flexSec, period));
        for (Periodic p : t.periodic) {
            if (p.extras.equals(extras)) {
                if (p.periodSec != period || p.flexSec != flex) {
                    p.periodSec = period;
                    p.flexSec = flex;
                    p.next = Math.min(p.next, after(now, period));
                    settingsChanged();
                }
                return;
            }
        }
        if (t.periodic.size() < MAX_PERIODIC && fits(k, extras)) {
            t.periodic.add(new Periodic(extras, period, flex, after(now, period)));
            settingsChanged();
        }
    }

    /** {@code now} and {@code sec} seconds, without overflow. */
    private static long after(long now, long sec) {
        return sec > (Long.MAX_VALUE >> 12) ? Long.MAX_VALUE : now + sec * 1000;
    }

    void removePeriodic(Key k, Map<String, Object> extras) {
        Target t = mTargets.get(k);
        if (t != null && t.periodic.removeIf(p -> p.extras.equals(extras))) {
            settingsChanged();
        }
    }

    // --- requests ----------------------------------------------------------------

    /**
     * {@code requestSync}: of {@code account} (null: each one in
     * {@code allowed}) and {@code authority} (null: every one of its type).
     */
    void request(AccountWire.Account account, String authority, TreeMap<String, Object> extras,
            Collection<AccountWire.Account> allowed, long now, long wallMs) {
        int source = flag(extras, UPLOAD) ? SOURCE_LOCAL : flag(extras, MANUAL) ? SOURCE_USER
                : authority == null ? SOURCE_POLL
                : extras.containsKey("feed") ? SOURCE_FEED : SOURCE_OTHER;
        for (AccountWire.Account a : account != null ? List.of(account)
                : new ArrayList<>(allowed)) {
            Set<String> authorities = new HashSet<>();
            for (AccountWire.SyncAdapter s : mWorld.adapters) {
                if (s.type.equals(a.type) && (authority == null || authority.equals(s.authority))
                        && authorities.add(s.authority)) {
                    request(new Key(a, s.authority), new TreeMap<>(extras), source, now, wallMs);
                }
            }
        }
    }

    private void request(Key k, TreeMap<String, Object> extras, int source, long now,
            long wallMs) {
        AccountWire.SyncAdapter a = adapter(k);
        int syncable = syncable(k);
        if (a == null || syncable == 0) {
            return;
        }
        if (flag(extras, MANUAL)) {
            extras.put(IGNORE_BACKOFF, true);
            extras.put(IGNORE_SETTINGS, true);
        }
        if (flag(extras, UPLOAD) && !a.supportsUploading) {
            return;
        }
        if (syncable < 0 && !a.alwaysSyncable) {
            // Its first sync, in place of what was asked, as on Android.
            extras = new TreeMap<>();
            extras.put(INITIALIZE, true);
        } else if (syncable > 0 && !allowed(k, extras)) {
            return;
        }
        enqueue(new Op(k, extras, source, now));
    }

    /** Whether the settings let a sync with {@code extras} run. */
    private boolean allowed(Key k, Map<String, Object> extras) {
        return flag(extras, IGNORE_SETTINGS) || (mMaster && automatically(k));
    }

    /** The same request twice is one; it runs at the earlier time. */
    private void enqueue(Op op) {
        int n = 0;
        for (Op o : mQueue) {
            if (o.key.equals(op.key)) {
                n++;
                if (o.extras.equals(op.extras)) {
                    o.notBefore = Math.min(o.notBefore, op.notBefore);
                    return;
                }
            }
        }
        if (n >= MAX_QUEUED || !fits(op.key, op.extras)) {
            return;
        }
        mQueue.add(op);
        mHost.save();
        mHost.changed(CHANGED_PENDING);
    }

    /**
     * Ends the syncs of {@code account} and {@code authority} (null: any) with
     * {@code extras} (null: any), waiting and running, among {@code allowed}.
     */
    void cancel(AccountWire.Account account, String authority, Map<String, Object> extras,
            Collection<AccountWire.Account> allowed, long wallMs) {
        boolean some = mQueue.removeIf(o -> matches(o, account, authority, extras, allowed));
        for (Run r : new ArrayList<>(mRunning)) {
            if (matches(r.op, account, authority, extras, allowed)) {
                cancel(r, wallMs);
            }
        }
        if (some) {
            mHost.save();
            mHost.changed(CHANGED_PENDING);
        }
    }

    private static boolean matches(Op o, AccountWire.Account account, String authority,
            Map<String, Object> extras, Collection<AccountWire.Account> allowed) {
        return allowed.contains(o.key.account)
                && (account == null || account.equals(o.key.account))
                && (authority == null || authority.equals(o.key.authority))
                && (extras == null || extras.equals(o.extras));
    }

    private void cancel(Run r, long wallMs) {
        if (!mRunning.remove(r)) {
            return;
        }
        mHost.cancel(r);
        Target t = mTargets.get(r.op.key);
        if (t != null) {
            t.status.syncs++;
            t.status.cancels++;
        }
        mHost.save();
        mHost.changed(CHANGED_ACTIVE | CHANGED_STATUS);
    }

    boolean active(AccountWire.Account account, String authority) {
        for (Run r : mRunning) {
            if (r.op.key.account.equals(account) && r.op.key.authority.equals(authority)) {
                return true;
            }
        }
        return false;
    }

    boolean pending(AccountWire.Account account, String authority) {
        for (Op o : mQueue) {
            if (o.key.account.equals(account) && o.key.authority.equals(authority)) {
                return true;
            }
        }
        return false;
    }

    List<Run> running() {
        return new ArrayList<>(mRunning);
    }

    /** The settings and status of {@code k}, or null when there are none. */
    Target of(Key k) {
        return mTargets.get(k);
    }

    // --- running -------------------------------------------------------------------

    /**
     * Starts what may run now. Returns when to look again, Long.MAX_VALUE for
     * not before something changes.
     */
    long tick(long now, long wallMs, Conditions c) {
        for (Run r : new ArrayList<>(mRunning)) {
            if (!met(r.op, c)) {
                // Its network is gone: it waits for the next one.
                mRunning.remove(r);
                mHost.cancel(r);
                again(r.op, r.op.extras, now);
                mHost.changed(CHANGED_ACTIVE);
            }
        }
        long wake = Long.MAX_VALUE;
        for (Map.Entry<Key, Target> e : mTargets.entrySet()) {
            Target t = e.getValue();
            for (Periodic p : t.periodic) {
                if (p.next <= now) {
                    p.next = after(now, p.periodSec);
                    mHost.save();
                    if (adapter(e.getKey()) != null && t.syncable != 0) {
                        request(e.getKey(), new TreeMap<>(p.extras), SOURCE_PERIODIC, now,
                                wallMs);
                    }
                }
                wake = Math.min(wake, p.next);
            }
        }
        List<Op> order = new ArrayList<>(mQueue);
        order.sort(Comparator.comparing((Op o) -> !o.is(EXPEDITED))
                .thenComparingLong(o -> o.notBefore));
        for (Op o : order) {
            AccountWire.SyncAdapter a = adapter(o.key);
            int syncable = syncable(o.key);
            if (a == null || syncable == 0
                    || (syncable > 0 && !o.is(INITIALIZE) && !allowed(o.key, o.extras))) {
                // Turned off, or out of the app's sight, since it was asked.
                mQueue.remove(o);
                mHost.save();
                mHost.changed(CHANGED_PENDING);
                continue;
            }
            long at = readyAt(o, now, wallMs);
            if (at > now) {
                wake = Math.min(wake, at);
                continue;
            }
            if (c.network && !c.charging && o.is(REQUIRE_CHARGING)) {
                wake = Math.min(wake, now + POWER_POLL_MS);
            }
            if (!met(o, c) || mRunning.size() >= MAX_RUNNING || busy(a)) {
                // The end of the other one, or the network, looks again.
                continue;
            }
            mQueue.remove(o);
            Run r = new Run(o, a, now, wallMs, syncable < 0);
            mRunning.add(r);
            mHost.save();
            mHost.changed(CHANGED_PENDING | CHANGED_ACTIVE);
            mHost.start(r);
        }
        return wake;
    }

    private boolean busy(AccountWire.SyncAdapter a) {
        for (Run r : mRunning) {
            if (r.adapter.uid == a.uid && r.adapter.service.equals(a.service)) {
                return true;
            }
        }
        return false;
    }

    private static boolean met(Op o, Conditions c) {
        return c.network && !(c.metered && o.is(DISALLOW_METERED))
                && (c.charging || !o.is(REQUIRE_CHARGING));
    }

    private long readyAt(Op o, long now, long wallMs) {
        Target t = mTargets.get(o.key);
        long at = o.notBefore;
        if (t != null && !o.is(IGNORE_BACKOFF)) {
            at = Math.max(at, t.backoffUntil);
            if (t.delayUntilMs > wallMs) {
                at = Math.max(at, now + (t.delayUntilMs - wallMs));
            }
        }
        return at;
    }

    /**
     * The adapter said whether the account is ready ({@code
     * onUnsyncableAccount}). The extras to sync with, or null when the run
     * is over.
     */
    Map<String, Object> ready(Run r, boolean yes, long now, long wallMs) {
        if (!mRunning.contains(r)) {
            return null;
        }
        if (!yes) {
            mRunning.remove(r);
            mHost.changed(CHANGED_ACTIVE);
            return null;
        }
        Target t = target(r.op.key);
        if (t != null && t.syncable < 0 && r.adapter.alwaysSyncable) {
            t.syncable = 1;
            settingsChanged();
            if (!allowed(r.op.key, r.op.extras)) {
                mRunning.remove(r);
                mHost.changed(CHANGED_ACTIVE);
                return null;
            }
        }
        return r.op.extras;
    }

    /** The end of {@code r}; one that was cancelled is not heard. */
    void finished(Run r, Result result, long now, long wallMs) {
        if (!mRunning.remove(r)) {
            return;
        }
        Target t = target(r.op.key);
        if (t == null) {
            mHost.changed(CHANGED_ACTIVE);
            return;
        }
        Status s = t.status;
        s.syncs++;
        if (!result.failed()) {
            t.backoffUntil = 0;
            t.backoffMs = 0;
            s.successMs = wallMs;
            s.successSource = r.op.source;
            s.firstFailureMs = 0;
        } else {
            s.failures++;
            s.failureMs = wallMs;
            s.failureSource = r.op.source;
            s.failure = result.error;
            if (s.firstFailureMs == 0) {
                s.firstFailureMs = wallMs;
            }
            backOff(t, now);
            retry(r.op, result, now);
        }
        t.delayUntilMs = result.delayUntilSec <= 0 ? 0
                : result.delayUntilSec > Long.MAX_VALUE / 1000 ? Long.MAX_VALUE
                : result.delayUntilSec * 1000;
        if (result.fullSync) {
            enqueue(new Op(r.op.key, new TreeMap<>(), r.op.source, now));
        }
        mHost.save();
        mHost.changed(CHANGED_ACTIVE | CHANGED_STATUS);
    }

    /** SyncManager.increaseBackoffSetting, without its jitter. */
    private static void backOff(Target t, long now) {
        if (now < t.backoffUntil) {
            return;
        }
        t.backoffMs = t.backoffMs <= 0 ? FIRST_BACKOFF_MS
                : Math.min(t.backoffMs * 2, MAX_BACKOFF_MS);
        t.backoffUntil = now + t.backoffMs;
    }

    /** SyncManager.maybeRescheduleSync. */
    private void retry(Op o, Result r, long now) {
        TreeMap<String, Object> extras = new TreeMap<>(o.extras);
        extras.remove(IGNORE_BACKOFF);
        if (o.is(DO_NOT_RETRY) && !r.inProgress) {
            return;
        }
        if (o.is(UPLOAD) && !r.inProgress) {
            // Both ways, after an upload that failed.
            extras.remove(UPLOAD);
            again(o, extras, now);
        } else if (r.tooManyRetries) {
            return;
        } else if (r.someProgress) {
            again(o, extras, now);
        } else if (r.inProgress) {
            again(o, extras, now + IN_PROGRESS_MS);
        } else if (r.softError) {
            again(o, extras, now);
        }
    }

    private void again(Op o, TreeMap<String, Object> extras, long notBefore) {
        enqueue(new Op(o.key, extras, o.source, notBefore));
    }

    // --- what is kept ----------------------------------------------------------------

    /** At least the bytes {@code s} is kept in. */
    private static int size(String s) {
        int n = 4;
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            n += c < 0x80 ? 1 : c < 0x800 ? 2 : 3;
        }
        return n;
    }

    /** At least the bytes {@code extras} are kept in. */
    static int size(Map<String, Object> extras) {
        int n = 0;
        for (Map.Entry<String, Object> e : extras.entrySet()) {
            n += size(e.getKey()) + 9;
            if (e.getValue() instanceof String s) {
                n += size(s);
            } else if (e.getValue() instanceof AccountWire.Account a) {
                n += size(a.name) + size(a.type);
            }
        }
        return n;
    }

    byte[] encode(long now, long wallMs) {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            out.writeInt(MAGIC);
            out.writeInt(VERSION);
            out.writeBoolean(mMaster);
            out.writeInt(mTargets.size());
            for (Map.Entry<Key, Target> e : mTargets.entrySet()) {
                write(out, e.getKey());
                Target t = e.getValue();
                out.writeInt(t.syncable);
                out.writeBoolean(t.automatically);
                out.writeLong(t.delayUntilMs);
                Status s = t.status;
                out.writeLong(s.successMs);
                out.writeInt(s.successSource);
                out.writeLong(s.failureMs);
                out.writeInt(s.failureSource);
                writeOpt(out, s.failure);
                out.writeLong(s.firstFailureMs);
                out.writeInt(s.syncs);
                out.writeInt(s.failures);
                out.writeInt(s.cancels);
                out.writeInt(t.periodic.size());
                for (Periodic p : t.periodic) {
                    write(out, p.extras);
                    out.writeLong(p.periodSec);
                    out.writeLong(p.flexSec);
                    out.writeLong(JobStore.toWall(p.next, now, wallMs));
                }
            }
            // One that runs now starts again when it did not end.
            List<Op> ops = new ArrayList<>(mQueue);
            for (Run r : mRunning) {
                ops.add(r.op);
            }
            out.writeInt(ops.size());
            for (Op o : ops) {
                write(out, o.key);
                write(out, o.extras);
                out.writeInt(o.source);
            }
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
        return bytes.toByteArray();
    }

    /**
     * Takes what {@link #encode} wrote; {@code setWorld} comes after it.
     * Nothing is taken of a state that cannot be read whole.
     */
    void decode(byte[] state, long now, long wallMs) throws IOException {
        Map<Key, Target> targets = new LinkedHashMap<>();
        List<Op> queue = new ArrayList<>();
        boolean master;
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(state))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                throw new IOException("not a sync state of version " + VERSION);
            }
            master = in.readBoolean();
            for (int n = in.readInt(); n > 0; n--) {
                Key k = readKey(in);
                Target t = new Target(++mIds);
                t.syncable = in.readInt();
                t.automatically = in.readBoolean();
                t.delayUntilMs = in.readLong();
                Status s = t.status;
                s.successMs = in.readLong();
                s.successSource = in.readInt();
                s.failureMs = in.readLong();
                s.failureSource = in.readInt();
                s.failure = in.readBoolean() ? readString(in) : null;
                s.firstFailureMs = in.readLong();
                s.syncs = in.readInt();
                s.failures = in.readInt();
                s.cancels = in.readInt();
                for (int p = in.readInt(); p > 0; p--) {
                    TreeMap<String, Object> extras = readExtras(in);
                    long period = in.readLong();
                    long flex = in.readLong();
                    // Not later than a period from now, whatever the clock did.
                    long next = Math.min(JobStore.toElapsed(in.readLong(), now, wallMs),
                            after(now, period));
                    t.periodic.add(new Periodic(extras, period, flex, next));
                }
                targets.put(k, t);
            }
            for (int n = in.readInt(); n > 0; n--) {
                Key k = readKey(in);
                TreeMap<String, Object> extras = readExtras(in);
                queue.add(new Op(k, extras, in.readInt(), now));
            }
        }
        mMaster = master;
        mTargets.clear();
        mTargets.putAll(targets);
        mQueue.clear();
        mQueue.addAll(queue);
    }

    /** Its length in bytes and UTF-8: writeUTF has a limit an app can pass. */
    private static void writeString(DataOutputStream out, String s) throws IOException {
        byte[] b = s.getBytes(StandardCharsets.UTF_8);
        out.writeInt(b.length);
        out.write(b);
    }

    private static String readString(DataInputStream in) throws IOException {
        int n = in.readInt();
        if (n < 0 || n > in.available()) {
            throw new IOException("a string of " + n + " bytes");
        }
        return new String(in.readNBytes(n), StandardCharsets.UTF_8);
    }

    private static void writeOpt(DataOutputStream out, String s) throws IOException {
        out.writeBoolean(s != null);
        if (s != null) {
            writeString(out, s);
        }
    }

    private static void write(DataOutputStream out, Key k) throws IOException {
        writeString(out, k.account.name);
        writeString(out, k.account.type);
        writeString(out, k.authority);
    }

    private static Key readKey(DataInputStream in) throws IOException {
        String name = readString(in);
        String type = readString(in);
        return new Key(new AccountWire.Account(name, type), readString(in));
    }

    /** The types ContentResolver.validateSyncExtrasBundle allows. */
    static boolean allowedValue(Object v) {
        return v == null || v instanceof Boolean || v instanceof Integer || v instanceof Long
                || v instanceof Float || v instanceof Double || v instanceof String
                || v instanceof AccountWire.Account;
    }

    private static void write(DataOutputStream out, SortedMap<String, Object> extras)
            throws IOException {
        out.writeInt(extras.size());
        for (Map.Entry<String, Object> e : extras.entrySet()) {
            writeString(out, e.getKey());
            Object v = e.getValue();
            if (v == null) {
                out.writeByte(0);
            } else if (v instanceof Boolean b) {
                out.writeByte(1);
                out.writeBoolean(b);
            } else if (v instanceof Integer i) {
                out.writeByte(2);
                out.writeInt(i);
            } else if (v instanceof Long l) {
                out.writeByte(3);
                out.writeLong(l);
            } else if (v instanceof Float f) {
                out.writeByte(4);
                out.writeFloat(f);
            } else if (v instanceof Double d) {
                out.writeByte(5);
                out.writeDouble(d);
            } else if (v instanceof String s) {
                out.writeByte(6);
                writeString(out, s);
            } else if (v instanceof AccountWire.Account a) {
                out.writeByte(7);
                writeString(out, a.name);
                writeString(out, a.type);
            } else {
                throw new IOException("an extra of type " + v.getClass());
            }
        }
    }

    private static TreeMap<String, Object> readExtras(DataInputStream in) throws IOException {
        TreeMap<String, Object> out = new TreeMap<>();
        for (int n = in.readInt(); n > 0; n--) {
            String k = readString(in);
            Object v;
            switch (in.readByte()) {
                case 0 -> v = null;
                case 1 -> v = in.readBoolean();
                case 2 -> v = in.readInt();
                case 3 -> v = in.readLong();
                case 4 -> v = in.readFloat();
                case 5 -> v = in.readDouble();
                case 6 -> v = readString(in);
                case 7 -> {
                    String name = readString(in);
                    v = new AccountWire.Account(name, readString(in));
                }
                default -> throw new IOException("an extra of an unknown type");
            }
            out.put(k, v);
        }
        return out;
    }
}
