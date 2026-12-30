package org.andruna.server;

import java.util.Set;

/**
 * Where the window of an activity is among the surfaces of its task window
 * (ADR 0108): above those of the activities below it in the task and below
 * those of the ones above it, as the window manager stacks them, whichever
 * was shown first. Plain Java, so the host tests run it.
 *
 * @param <T> what names an activity (its token)
 */
final class ActivityOrder<T> {
    /** What z orders of new windows are apart, so that others fit between them. */
    static final int STEP = 1024;

    /** Nothing below it shows through. */
    final boolean opaque;
    /** An activity below it does not finish. */
    final boolean overAnother;
    final Set<T> below;
    final Set<T> above;

    ActivityOrder(boolean opaque, boolean overAnother, Set<T> below, Set<T> above) {
        this.opaque = opaque;
        this.overAnother = overAnother;
        this.below = below;
        this.above = above;
    }

    /**
     * Whether its window may draw into the task window's main surface, which
     * is below all others: not while one of an activity below it is shown on
     * another surface ({@code shownBelow}) or may come back to one, since it
     * would have the focus and not be seen.
     */
    boolean mayTakeMain(boolean shownBelow) {
        return !shownBelow && (opaque || !overAnother);
    }

    /**
     * A z order below {@code above}, the lowest of the activities above, and
     * over {@code under}, the highest that is below that one (0: the main
     * surface).
     */
    static int between(int under, int above) {
        return Math.max(1, under + (above - under) / 2);
    }
}
