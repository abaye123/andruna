package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.function.BooleanSupplier;
import java.util.function.Supplier;

/**
 * Which app processes may use the camera, the microphone and the location
 * now (ADR 0248): as Android, the app holds these permissions only while it
 * is in use. A process may use all three while it shows an activity, and
 * those its foreground services are of the type of, when such a service was
 * started while the app was in use (OomAdjuster's
 * {@code PROCESS_CAPABILITY_FOREGROUND_*}). A binding made with
 * {@code BIND_INCLUDE_CAPABILITIES} passes them on.
 *
 * <p>What a process gains it has at once. What it loses it keeps for
 * {@link #SETTLE_MS}, as AppOpsUidStateTrackerImpl does, so that going from
 * one activity to another, or from a window to a foreground service, is not
 * a gap.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class WhileInUse {
    // ActivityManager.PROCESS_CAPABILITY_FOREGROUND_*.
    static final int LOCATION = 1;
    static final int CAMERA = 1 << 1;
    static final int MICROPHONE = 1 << 2;
    static final int ALL = LOCATION | CAMERA | MICROPHONE;

    /** AppOpsManager's TOP_STATE_SETTLE_TIME and FG_SERVICE_STATE_SETTLE_TIME. */
    static final long SETTLE_MS = 5_000;

    // ServiceInfo.FOREGROUND_SERVICE_TYPE_*.
    private static final int TYPE_LOCATION = 1 << 3;
    private static final int TYPE_CAMERA = 1 << 6;
    private static final int TYPE_MICROPHONE = 1 << 7;
    /**
     * Build.VERSION_CODES.R: from it on a foreground service needs the type
     * for the camera and the microphone (OomAdjuster's
     * CAMERA_MICROPHONE_CAPABILITY_CHANGE_ID).
     */
    private static final int API_30 = 30;

    private static final class Entry {
        /** What the process may use. */
        int has;
        /** When it loses what it has beyond what it is due; NEVER for nothing. */
        long losesAt = NEVER;
    }

    static final long NEVER = Long.MAX_VALUE;

    private final Map<Integer, Entry> mEntries = new HashMap<>();

    /**
     * What a foreground service of {@code type} gives the process of an app
     * that targets {@code targetSdk}.
     */
    static int ofService(int type, int targetSdk) {
        int c = (type & TYPE_LOCATION) != 0 ? LOCATION : 0;
        if (targetSdk < API_30) {
            return c | CAMERA | MICROPHONE;
        }
        return c | ((type & TYPE_CAMERA) != 0 ? CAMERA : 0)
                | ((type & TYPE_MICROPHONE) != 0 ? MICROPHONE : 0);
    }

    /** Whether the activities that give a process {@code state} (-1 without any) are in sight. */
    static boolean visible(int state) {
        return state >= 0 && state <= ProcessRanking.IMPORTANT_FOREGROUND;
    }

    /** What each of {@code processes} is due now, by pid. */
    static Map<Integer, Integer> due(Map<Integer, ProcessRanking.Facts> processes) {
        Map<Integer, Integer> due = new HashMap<>();
        for (Map.Entry<Integer, ProcessRanking.Facts> e : processes.entrySet()) {
            ProcessRanking.Facts f = e.getValue();
            due.put(e.getKey(), visible(f.activities) ? ALL : f.serviceUses);
        }
        // Only ever adds, so this ends.
        boolean changed = true;
        while (changed) {
            changed = false;
            for (Map.Entry<Integer, ProcessRanking.Facts> e : processes.entrySet()) {
                int mine = due.get(e.getKey());
                int with = mine;
                for (ProcessRanking.Client c : e.getValue().clients) {
                    if (c.passesUses) {
                        with |= due.getOrDefault(c.pid, 0);
                    }
                }
                if (with != mine) {
                    due.put(e.getKey(), with);
                    changed = true;
                }
            }
        }
        return due;
    }

    /** Takes what the processes are {@code due} at {@code now}. Call again at {@link #next}. */
    synchronized void update(Map<Integer, Integer> due, long now) {
        mEntries.keySet().retainAll(due.keySet());
        for (Map.Entry<Integer, Integer> d : due.entrySet()) {
            Entry e = mEntries.computeIfAbsent(d.getKey(), p -> new Entry());
            e.has |= d.getValue();
            if (e.has == d.getValue()) {
                e.losesAt = NEVER;
            } else if (e.losesAt == NEVER) {
                e.losesAt = now + SETTLE_MS;
            } else if (now >= e.losesAt) {
                e.has = d.getValue();
                e.losesAt = NEVER;
            }
        }
    }

    /** What {@code pid} may use; nothing for a process that is not known. */
    synchronized int of(int pid) {
        Entry e = mEntries.get(pid);
        return e != null ? e.has : 0;
    }

    /** When the next process loses something, or NEVER. */
    synchronized long next() {
        long next = NEVER;
        for (Entry e : mEntries.values()) {
            next = Math.min(next, e.losesAt);
        }
        return next;
    }

    /**
     * What {@code work}, which can take long, gives; null unless the app
     * {@code may} have it both before and after.
     */
    static <T> T during(BooleanSupplier may, Supplier<T> work) {
        T r = may.getAsBoolean() ? work.get() : null;
        return r != null && may.getAsBoolean() ? r : null;
    }

    /** {@code uses} as sysd reads them: words joined by commas, "-" for none. */
    static String words(int uses) {
        StringBuilder b = new StringBuilder();
        String[] names = {"location", "camera", "microphone"};
        for (int i = 0; i < names.length; i++) {
            if ((uses & 1 << i) != 0) {
                b.append(b.length() > 0 ? "," : "").append(names[i]);
            }
        }
        return b.length() > 0 ? b.toString() : "-";
    }
}
