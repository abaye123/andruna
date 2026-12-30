package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Predicate;

/**
 * The open forms of the autofill service, which hold what the user typed: a
 * form that ends holds nothing any more (ADR 0208). {@code A} is an
 * activity's token.
 */
final class FormSessions<A, S extends FormSessions.Form<A>> {
    /** A form of one activity. */
    interface Form<A> {
        int id();

        A activity();

        /** Drops what was typed. */
        void clear();
    }

    private final Map<Integer, S> mById = new HashMap<>();

    void put(S s) {
        mById.put(s.id(), s);
    }

    S get(int id) {
        return mById.get(id);
    }

    void end(S s) {
        mById.remove(s.id());
        s.clear();
    }

    /** The open forms now. */
    Collection<S> all() {
        return new ArrayList<>(mById.values());
    }

    /** Those of activities that are no more, as Android's PruneTask finds them. */
    List<S> abandoned(Predicate<A> known) {
        List<S> out = new ArrayList<>();
        for (S s : mById.values()) {
            if (!known.test(s.activity())) {
                out.add(s);
            }
        }
        return out;
    }
}
