package org.andruna.server;

import java.util.HashSet;
import java.util.Set;
import java.util.function.IntFunction;
import java.util.function.Predicate;

/**
 * Who muted the microphone (ADR 0273). It is muted for every app while an
 * app that muted it runs, in whichever of its processes (ADR 0262); any app turns it on again for all. A phone
 * keeps the mute of an app that ended; here nothing shows the user that the
 * microphone is muted, so it ends with that app. Plain Java, so it is tested
 * on the host (MicrophoneMuteTest).
 */
final class MicrophoneMute {
    private final IntFunction<String> mAppOf;
    private final Predicate<String> mRuns;
    /** The packages of those that muted it. */
    private final Set<String> mMuters = new HashSet<>();

    /**
     * {@code appOf}: the package of the running app process of that id, or
     * null; {@code runs}: whether a process of that package runs. Neither
     * knows a process any more when {@link #ended} is called for it.
     */
    MicrophoneMute(IntFunction<String> appOf, Predicate<String> runs) {
        mAppOf = appOf;
        mRuns = runs;
    }

    synchronized boolean muted() {
        return !mMuters.isEmpty();
    }

    /** The process {@code pid} mutes it or turns it on; whether that changed it. */
    synchronized boolean set(int pid, boolean on) {
        boolean before = muted();
        if (!on) {
            mMuters.clear();
        } else {
            // A call that is handled after its process ended would stay.
            String app = mAppOf.apply(pid);
            if (app != null) {
                mMuters.add(app);
            }
        }
        return muted() != before;
    }

    /** An app process ended; whether that turned it on. */
    synchronized boolean ended() {
        return mMuters.removeIf(app -> !mRuns.test(app)) && !muted();
    }
}
