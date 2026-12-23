package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.IntUnaryOperator;

/**
 * Who asked to be told when the mode of an app op changes
 * ({@code AppOpsManager.startWatchingMode}), and what they are told, as
 * Android's AppOpsService. The modes are not stored anywhere: they follow
 * from permissions, special accesses and from whether an app is in use. So
 * this keeps the modes of the watched packages as they were last, and a
 * change is what differs from them.
 *
 * <p>Plain Java, so the host tests run it.
 *
 * @param <K> a watcher's callback
 */
final class ModeWatchers<K> {
    /** {@code AppOpsManager.OP_NONE}: a watcher of a package names no op. */
    static final int NONE = -1;
    // AppOpsManager's flags.
    static final int FOREGROUND_CHANGES = 1;
    static final int ON_SWITCHED_OP = 1 << 1;
    /** Android's ModeCallback.ALL_OPS: each op that has the changed mode. */
    private static final int ALL = -2;

    interface Modes {
        /** The uid of the package, negative when it is not installed. */
        int uid(String packageName);

        /** The mode that is set for the op. */
        int set(int op, String packageName);

        /** The mode the op has now: as set, or what the foreground makes of it. */
        int now(int op, String packageName);
    }

    /** One callback to make. */
    static final class Call<K> {
        final K to;
        /** The uid of the watcher. */
        final int watcher;
        final int op;
        final int uid;
        final String packageName;

        Call(K to, int watcher, int op, int uid, String packageName) {
            this.to = to;
            this.watcher = watcher;
            this.op = op;
            this.uid = uid;
            this.packageName = packageName;
        }

        @Override
        public String toString() {
            return to + ":" + op + ":" + packageName;
        }
    }

    private static final class Watcher {
        final int uid;
        final boolean others;
        final int flags;
        /** The op it is told: an op, ALL or NONE (the one that changed). */
        final int told;
        final Set<Integer> ops = new HashSet<>();
        final Set<String> packages = new HashSet<>();

        Watcher(int uid, boolean others, int flags, int told) {
            this.uid = uid;
            this.others = others;
            this.flags = flags;
            this.told = told;
        }
    }

    private final int mOps;
    private final IntUnaryOperator mSwitch;
    private final Modes mModes;
    private final Map<K, Watcher> mWatchers = new HashMap<>();
    /** By package, the modes of each op that is its own switch: as set, then now. */
    private final Map<String, int[][]> mKnown = new HashMap<>();

    /**
     * @param ops the number of ops
     * @param switchOf {@code AppOpsManager.opToSwitch}: the op whose mode an op has
     */
    ModeWatchers(int ops, IntUnaryOperator switchOf, Modes modes) {
        mOps = ops;
        mSwitch = switchOf;
        mModes = modes;
    }

    /**
     * Adds what {@code who} watches: the op ({@link #NONE} for none) and the
     * package (null for none). The flags count the first time only.
     *
     * @param others whether it is told of other uids than its own
     * @param seen the packages it can be told of
     * @return whether {@code who} is new
     */
    synchronized boolean add(K who, int uid, boolean others, int op, String packageName,
            int flags, Collection<String> seen) {
        int switched = op != NONE ? mSwitch.applyAsInt(op) : NONE;
        Watcher w = mWatchers.get(who);
        boolean isNew = w == null;
        if (isNew) {
            w = new Watcher(uid, others, flags, (flags & ON_SWITCHED_OP) != 0 ? switched
                    : op == NONE ? ALL : op);
            mWatchers.put(who, w);
        }
        if (switched != NONE) {
            w.ops.add(switched);
        }
        if (packageName != null) {
            w.packages.add(packageName);
        }
        for (String p : seen) {
            mKnown.computeIfAbsent(p, this::modes);
        }
        return isNew;
    }

    synchronized boolean remove(K who) {
        boolean was = mWatchers.remove(who) != null;
        if (mWatchers.isEmpty()) {
            mKnown.clear();
        }
        return was;
    }

    private int[][] modes(String packageName) {
        int[][] m = new int[2][mOps];
        for (int op = 0; op < mOps; op++) {
            if (mSwitch.applyAsInt(op) == op) {
                m[0][op] = mModes.set(op, packageName);
                m[1][op] = mModes.now(op, packageName);
            }
        }
        return m;
    }

    /** What to tell after the modes of {@code packageName} may have changed. */
    synchronized List<Call<K>> changed(String packageName) {
        List<Call<K>> calls = new ArrayList<>();
        if (mWatchers.isEmpty()) {
            return calls;
        }
        int uid = mModes.uid(packageName);
        if (uid < 0) {
            mKnown.remove(packageName);
            return calls;
        }
        int[][] is = modes(packageName);
        int[][] was = mKnown.put(packageName, is);
        if (was == null) {
            // New here, so nobody was told anything else.
            return calls;
        }
        for (int op = 0; op < mOps; op++) {
            boolean set = is[0][op] != was[0][op];
            if (!set && is[1][op] == was[1][op]) {
                continue;
            }
            for (Map.Entry<K, Watcher> e : mWatchers.entrySet()) {
                Watcher w = e.getValue();
                if ((!w.others && w.uid != uid)
                        || !(w.ops.contains(op) || (set && w.packages.contains(packageName)))
                        || !(set || (w.flags & FOREGROUND_CHANGES) != 0)) {
                    continue;
                }
                if (w.told != ALL) {
                    calls.add(new Call<>(e.getKey(), w.uid, w.told == NONE ? op : w.told, uid,
                            packageName));
                    continue;
                }
                for (int o = 0; o < mOps; o++) {
                    if (mSwitch.applyAsInt(o) == op) {
                        calls.add(new Call<>(e.getKey(), w.uid, o, uid, packageName));
                    }
                }
            }
        }
        return calls;
    }
}
