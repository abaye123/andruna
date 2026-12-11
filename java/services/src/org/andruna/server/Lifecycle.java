package org.andruna.server;

import java.util.List;
import java.util.function.Supplier;

import org.andruna.server.ActivityLife.State;

/**
 * Brings the activities of one process to the states they should have
 * (docs/plan/activity-process-model.md, stage 2). Every event (a call of
 * the app, a change of its window, a time limit) changes the model and then
 * calls {@link #reconcile}, which compares each activity's wanted state with
 * its own and sends what is missing, at most one transition per activity at
 * a time.
 *
 * <p>The wanted state follows from the back stack and the window:
 * <ul>
 * <li>the top activity of a visible window is resumed, and it is the top
 *     resumed one while the window has the focus; it is paused while
 *     something the system opened for it is in front ({@link App#held});
 * <li>one below it is stopped, or paused when only translucent ones cover
 *     it;
 * <li>in a minimized window every activity is stopped;
 * <li>one that does not stay in the history finishes where it would stop
 *     below another ({@link App#leave});
 * <li>a finishing one is destroyed.
 * </ul>
 *
 * <p>The order is Android's: the activity in front pauses before the next
 * one resumes, and an activity stops, or is destroyed after it finished,
 * once the next one has resumed and drawn (its main thread was idle), so
 * the window never shows nothing in between. A configuration change goes
 * only to an activity that is visible; a stopped one gets it on its way
 * back.
 *
 * <p>When the window closes, every activity is destroyed at once: the app
 * runs onPause, onStop and onDestroy of each, the top one first.
 *
 * <p>Nothing here waits: what must wait for a report or a time limit is
 * looked at again by the next call, at the latest at the time
 * {@link #reconcile} returns. Not thread-safe: called under
 * {@link ActivityTaskManagerService}'s lock. Plain Java, so the host tests
 * run it.
 *
 * @param <A> the activity
 */
final class Lifecycle<A> {
    /** How long an activity may take to pause before the next one resumes. */
    static final long PAUSE_LIMIT_MS = 500;
    /** How long it may take to stop or to be destroyed; Android's limits. */
    static final long STOP_LIMIT_MS = 11_000;
    static final long DESTROY_LIMIT_MS = 10_000;
    /**
     * How long after it resumed an activity counts as shown when it is
     * never idle: then the ones it covers stop.
     */
    static final long IDLE_LIMIT_MS = 2_000;

    /** A task window, as Windows shows it. */
    enum Window {
        FOCUSED, VISIBLE, MINIMIZED
    }

    /**
     * A handler of Windows opened for an activity (the browser): the
     * activity stays paused until its window lost the focus and has it
     * again, or for {@link #LIMIT_MS} when the window kept the focus or did
     * not have it.
     */
    static final class Handoff {
        static final long LIMIT_MS = 3000;

        private boolean mOpened;
        private boolean mLeft;
        private boolean mOver;

        /** The handler opened; it may have taken the focus before. */
        void opened() {
            mOpened = true;
        }

        /** The window's state changed since the handler was asked for. */
        void window(Window w) {
            if (w == Window.FOCUSED) {
                mOver |= mLeft;
            } else {
                mLeft = true;
            }
        }

        /** {@link #LIMIT_MS} passed since it opened. */
        void limit() {
            mOver |= !mLeft;
        }

        /** Whether the activity is paused for it. */
        boolean holds() {
            return mOpened && !mOver;
        }
    }

    /**
     * The app's side. The methods that send return false when the process
     * is gone.
     */
    interface App<A> {
        ActivityLife life(A a);

        /** Whether nothing below it shows through. */
        boolean opaque(A a);

        /**
         * Whether it stays paused on top: something of the system, or another
         * app's activity it started, is in front of it.
         */
        boolean held(A a);

        /**
         * {@code a} is covered and would stop. Finishes it instead, and
         * returns true, when it does not stay in the history
         * ({@code FLAG_ACTIVITY_NO_HISTORY}).
         */
        boolean leave(A a);

        /**
         * Whether the window takes its attributes (orientation, minimum
         * size, aspect limits) from {@code a} rather than from the one below.
         */
        boolean shapesWindow(A a);

        /**
         * Asks for the window's configuration with {@code a} on top of it,
         * when it is not created yet or the window has another one's
         * attributes. Returns 0 when it is there, else the time to go on
         * without it.
         */
        long prepare(A a, long now);

        /**
         * Gives the window the attributes of {@code a}, resumed on top, if
         * they changed. Returns when to look again because the last change
         * was less than {@link #RESHAPE_INTERVAL_MS} ago, else
         * {@link ActivityLife#NEVER}.
         */
        long reshape(A a, long now);

        /** Creates it with its saved state, and resumes or pauses it. */
        boolean launch(A a, boolean resume);

        /** Resumes it with the results and new intents it waits for. */
        boolean resume(A a);

        /** Makes it visible without resuming it. */
        boolean start(A a);

        boolean pause(A a, boolean finishing, boolean userLeaving);

        boolean stop(A a);

        boolean destroy(A a, boolean finishing);

        void topResumed(A a, boolean top);

        /**
         * Brings it to its window's configuration, if that changed. True
         * when that takes a relaunch, which ends resumed (with the results
         * it waits for) or paused.
         */
        boolean configure(A a, boolean resume);

        /** Delivers the results and new intents that came while it is resumed. */
        void deliver(A a);

        /** It is no longer there: never created, or not destroyed in time. */
        void gone(A a);
    }

    /** An activity that changes its orientation again and again changes the window this often. */
    static final long RESHAPE_INTERVAL_MS = 500;

    private final App<A> mApp;

    Lifecycle(App<A> app) {
        mApp = app;
    }

    /**
     * Sends what the activities of a process need now. {@code stack}: them,
     * bottom to top, the finishing ones included. Returns when to look
     * again without another event, or {@link ActivityLife#NEVER}.
     */
    long reconcile(Supplier<List<A>> stack, Window window, boolean closing, long now) {
        // Some steps are done at once and let the next one go: each pass
        // starts from the model as it is then.
        for (int pass = 0; pass < 1000; pass++) {
            Pass p = new Pass(stack.get(), window, now);
            if (!(closing ? p.close() : p.run())) {
                return p.mNext;
            }
        }
        throw new IllegalStateException("the activities do not settle");
    }

    /**
     * The activity whose attributes the window has: the topmost one that is
     * not finishing and shapes it ({@link App#shapesWindow}), else the
     * topmost one; null without one.
     */
    A shaping(List<A> stack) {
        A top = null;
        for (int i = stack.size() - 1; i >= 0; i--) {
            A a = stack.get(i);
            if (mApp.life(a).finishing()) {
                continue;
            }
            if (mApp.shapesWindow(a)) {
                return a;
            }
            top = top != null ? top : a;
        }
        return top;
    }

    /** One look at the activities. */
    private final class Pass {
        private final List<A> mStack;
        private final Window mWindow;
        private final long mNow;
        /** The topmost one that does not finish, or null. */
        private final A mTop;
        private long mNext = ActivityLife.NEVER;

        Pass(List<A> stack, Window window, long now) {
            mStack = stack;
            mWindow = window;
            mNow = now;
            A top = null;
            for (A a : stack) {
                if (!mApp.life(a).finishing()) {
                    top = a;
                }
            }
            mTop = top;
        }

        private void lookAgain(long at) {
            mNext = Math.min(mNext, at);
        }

        /** True when something was done that another pass may build on. */
        boolean run() {
            return expired() || pauseFront() || moveAll();
        }

        boolean close() {
            for (int i = mStack.size() - 1; i >= 0; i--) {
                A a = mStack.get(i);
                if (lost(a)) {
                    return true;
                }
                destroy(a);
                lookAgain(mApp.life(a).deadline());
            }
            return false;
        }

        /** Forgets a finishing activity the app does not have, or no longer answers for. */
        private boolean lost(A a) {
            ActivityLife life = mApp.life(a);
            if (life.finishing() && (life.state() == State.INITIALIZING
                    || (life.state() == State.FINISHING && mNow >= life.deadline()))) {
                mApp.gone(a);
                return true;
            }
            return false;
        }

        private boolean expired() {
            boolean changed = false;
            for (A a : mStack) {
                if (lost(a)) {
                    return true;
                }
                changed |= mApp.life(a).expire(mNow);
                lookAgain(mApp.life(a).deadline());
            }
            return changed;
        }

        private State wanted(A a, boolean covered) {
            if (mApp.life(a).finishing()) {
                return State.DESTROYED;
            }
            if (mWindow == Window.MINIMIZED || covered) {
                return State.STOPPED;
            }
            return a == mTop && !mApp.held(a) ? State.RESUMED : State.PAUSED;
        }

        private boolean covers(A a) {
            return !mApp.life(a).finishing() && mApp.opaque(a);
        }

        /** Pauses every resumed activity that should not be. */
        private boolean pauseFront() {
            boolean covered = false;
            for (int i = mStack.size() - 1; i >= 0; i--) {
                A a = mStack.get(i);
                ActivityLife life = mApp.life(a);
                State wanted = wanted(a, covered);
                covered |= covers(a);
                // The last one finishes: its destruction pauses it.
                if (life.state() != State.RESUMED || wanted == State.RESUMED
                        || (wanted == State.DESTROYED && mTop == null)) {
                    continue;
                }
                if (life.topResumed()) {
                    life.setTopResumed(false);
                    mApp.topResumed(a, false);
                }
                boolean finishing = life.finishing();
                life.move(State.PAUSED, mNow + PAUSE_LIMIT_MS,
                        () -> mApp.pause(a, finishing, !finishing));
                lookAgain(life.deadline());
            }
            return false;
        }

        private boolean moveAll() {
            boolean changed = false;
            boolean covered = false;
            for (int i = mStack.size() - 1; i >= 0; i--) {
                A a = mStack.get(i);
                State wanted = wanted(a, covered);
                covered |= covers(a);
                if (!mApp.life(a).settled()) {
                    continue;
                }
                switch (wanted) {
                    case RESUMED:
                        bringToFront(a);
                        break;
                    case PAUSED:
                        changed |= keepVisible(a);
                        break;
                    case STOPPED:
                        if (covered(a) && mApp.leave(a)) {
                            changed = true;
                        } else {
                            stop(a);
                        }
                        break;
                    default:
                        if (mApp.life(a).state() == State.STOPPED || topShown()) {
                            destroy(a);
                        }
                        break;
                }
                lookAgain(mApp.life(a).deadline());
            }
            return changed;
        }

        /** Whether another activity is resumed, or did not report its pause yet. */
        private boolean anotherInFront(A a) {
            for (A o : mStack) {
                ActivityLife life = mApp.life(o);
                if (o != a && (life.resumes() || life.state() == State.PAUSING)) {
                    return true;
                }
            }
            return false;
        }

        private void bringToFront(A a) {
            ActivityLife life = mApp.life(a);
            if (life.state() == State.RESUMED) {
                lookAgain(mApp.reshape(a, mNow));
                if (mApp.configure(a, true)) {
                    life.relaunching(true);
                    return;
                }
                mApp.deliver(a);
                boolean focused = mWindow == Window.FOCUSED;
                if (life.topResumed() != focused) {
                    life.setTopResumed(focused);
                    mApp.topResumed(a, focused);
                }
                return;
            }
            // Asked for while the one in front still pauses, to lose no time.
            if (!prepared(a) || anotherInFront(a)) {
                return;
            }
            if (life.state() == State.INITIALIZING) {
                life.launch(true, () -> mApp.launch(a, true));
            } else if (mApp.configure(a, true)) {
                life.relaunching(true);
            } else {
                life.move(State.RESUMED, ActivityLife.NEVER, () -> mApp.resume(a));
            }
        }

        private boolean prepared(A a) {
            long until = mApp.prepare(a, mNow);
            if (until > 0) {
                lookAgain(until);
            }
            return until == 0;
        }

        /** {@code a} shows below the top one, or is the top one and held. */
        private boolean keepVisible(A a) {
            ActivityLife life = mApp.life(a);
            switch (life.state()) {
                case INITIALIZING:
                    if (prepared(a)) {
                        life.launch(false, () -> mApp.launch(a, false));
                    }
                    return false;
                case STOPPED:
                    if (!mApp.start(a)) {
                        return false;
                    }
                    life.started();
                    return true;
                case PAUSED:
                    if (mApp.configure(a, false)) {
                        life.relaunching(false);
                    }
                    return false;
                default:
                    return false;
            }
        }

        /** Whether another activity is there in front of {@code a}, which is to stop. */
        private boolean covered(A a) {
            return a != mTop && mTop != null && mApp.life(a).state() == State.PAUSED
                    && topShown();
        }

        private void stop(A a) {
            ActivityLife life = mApp.life(a);
            if (life.state() == State.PAUSED && topShown()) {
                life.move(State.STOPPED, mNow + STOP_LIMIT_MS, () -> mApp.stop(a));
            } else if (life.fresh() && mStack.size() == 1 && prepared(a)) {
                // The window was minimized while the app starts: its first
                // activity is created all the same, then stopped.
                life.launch(false, () -> mApp.launch(a, false));
            }
        }

        /** Whether the top activity is there to see, so that others may go. */
        private boolean topShown() {
            if (mTop == null || mWindow == Window.MINIMIZED) {
                return true;
            }
            ActivityLife life = mApp.life(mTop);
            if (life.state() != State.RESUMED) {
                return mApp.held(mTop) && life.state() == State.PAUSED;
            }
            if (life.wasIdle() || mNow >= life.resumedAt() + IDLE_LIMIT_MS) {
                return true;
            }
            lookAgain(life.resumedAt() + IDLE_LIMIT_MS);
            return false;
        }

        private void destroy(A a) {
            ActivityLife life = mApp.life(a);
            boolean finishing = life.finishing();
            life.destroy(mNow + DESTROY_LIMIT_MS, () -> mApp.destroy(a, finishing));
        }
    }
}
