package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * The app processes a service knows, one run of each (ADR 0262). Whoever asks
 * says which process is meant: the main one of a package, every one of it, or
 * one by its key or its id.
 *
 * <p>Not synchronized: guarded as its owner guards it. Plain Java, so the
 * host tests run it.
 *
 * @param <P> one run of a process
 */
final class ProcessTable<P extends ProcessTable.Process> {
    interface Process {
        ProcessKey key();

        int pid();

        /** Whether it is the package's main process. */
        boolean isMain();
    }

    private final Map<ProcessKey, P> mByKey = new HashMap<>();

    /** Adds {@code p}, in place of the last run of the same process. */
    void put(P p) {
        mByKey.put(p.key(), p);
    }

    /** {@code p} ended; a newer run of the process stays. */
    boolean remove(P p) {
        return mByKey.remove(p.key(), p);
    }

    /** The run {@code pid} ended. */
    void removePid(int pid) {
        mByKey.values().removeIf(p -> p.pid() == pid);
    }

    P get(ProcessKey key) {
        return mByKey.get(key);
    }

    /** The main process of {@code packageName}, or null. */
    P main(String packageName) {
        for (P p : mByKey.values()) {
            if (p.isMain() && p.key().packageName.equals(packageName)) {
                return p;
            }
        }
        return null;
    }

    /** Every process of {@code packageName}, the main one first, then by name. */
    List<P> of(String packageName) {
        List<P> all = new ArrayList<>();
        for (P p : mByKey.values()) {
            if (p.key().packageName.equals(packageName)) {
                all.add(p);
            }
        }
        all.sort(Comparator.comparing((P p) -> !p.isMain())
                .thenComparing(p -> p.key().processName));
        return all;
    }

    /** The process {@code pid}, or null. */
    P byPid(int pid) {
        for (P p : mByKey.values()) {
            if (p.pid() == pid) {
                return p;
            }
        }
        return null;
    }

    /** The process {@code pid} when it is a run of {@code key}, or null. */
    P run(ProcessKey key, int pid) {
        P p = mByKey.get(key);
        return p != null && p.pid() == pid ? p : null;
    }

    /** Every process; a view. */
    Collection<P> values() {
        return Collections.unmodifiableCollection(mByKey.values());
    }
}
