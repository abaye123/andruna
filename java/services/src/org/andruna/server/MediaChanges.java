package org.andruna.server;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.BiConsumer;

/**
 * What the media store changes for an app (ADR 0255): several items one by
 * one, and the items of other apps that the user let it change.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class MediaChanges {
    interface Change<T> {
        void apply(T item) throws IOException;
    }

    private MediaChanges() {}

    /**
     * Applies {@code change} to each of {@code items}, also after one that
     * failed, which {@code failed} is told; those that did not. What {@code
     * failed} throws ends it.
     */
    static <T> List<T> each(Collection<T> items, Change<T> change,
            BiConsumer<T, Exception> failed) {
        List<T> done = new ArrayList<>();
        for (T i : items) {
            try {
                change.apply(i);
                done.add(i);
            } catch (IOException | SecurityException e) {
                failed.accept(i, e);
            }
        }
        return done;
    }

    /**
     * The items that the user let an app change, until its process ends. For
     * what only the store keeps of them; the files themselves sysd decides
     * about.
     */
    static final class Allowed {
        private final Map<Integer, Set<Long>> mItems = new HashMap<>();
        /** How many processes of an app ended. */
        private final Map<Integer, Integer> mEnded = new HashMap<>();

        /** To be asked for before the user is, for {@link #add}. */
        synchronized int process(int uid) {
            return mEnded.getOrDefault(uid, 0);
        }

        /**
         * The user allowed {@code uid} the items while its process was {@code
         * process}; false when that ended meanwhile: the next one has to ask.
         */
        synchronized boolean add(int uid, int process, Collection<Long> items) {
            if (process(uid) != process) {
                return false;
            }
            mItems.computeIfAbsent(uid, u -> new HashSet<>()).addAll(items);
            return true;
        }

        synchronized boolean has(int uid, long item) {
            Set<Long> s = mItems.get(uid);
            return s != null && s.contains(item);
        }

        /** The app's process ended, or it is gone. */
        synchronized void ended(int uid) {
            mItems.remove(uid);
            mEnded.merge(uid, 1, Integer::sum);
        }
    }
}
