package org.andruna.server;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Random;

import org.andruna.server.ActivityLife.State;
import org.andruna.server.Lifecycle.Window;

/**
 * Host test of {@link Lifecycle} with a simulated app: it runs what it is
 * sent in order on its main thread, calls the activity's callbacks, and
 * reports at once, late, twice or never. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class LifecycleTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void same(List<String> got, String... want) {
        if (!got.equals(Arrays.asList(want))) {
            sFailures++;
            System.out.println("FAIL at line "
                    + new Throwable().getStackTrace()[1].getLineNumber()
                    + "\n  wanted " + Arrays.asList(want) + "\n  got    " + got);
        }
        got.clear();
    }

    /** How the app answers. */
    enum Reports {
        AT_ONCE, TWICE, NEVER
    }

    /** One activity, with what the app really has of it. */
    static final class Act {
        final String name;
        final ActivityLife life = new ActivityLife();
        boolean opaque = true;
        boolean held;
        boolean noHistory;
        int results;
        int config;
        /** What it asks of the window, 0 for nothing; and when it did while resumed. */
        int shape;
        long reshapedAt = -Lifecycle.RESHAPE_INTERVAL_MS;
        /** Asked the window for its configuration; answered when 0. */
        long until;
        boolean asked;
        /** In the app: 0 not there, 1 created and stopped, 2 started and paused, 3 resumed. */
        int real;

        Act(String name) {
            this.name = name;
        }
    }

    /** The system's model and the app process. */
    static final class Sim implements Lifecycle.App<Act> {
        final List<Act> stack = new ArrayList<>();
        final List<String> log = new ArrayList<>();
        final Lifecycle<Act> lifecycle = new Lifecycle<>(this);
        final ArrayDeque<Runnable> app = new ArrayDeque<>();
        Window window = Window.FOCUSED;
        boolean closing;
        long now = 1000;
        long next = ActivityLife.NEVER;
        Reports reports = Reports.AT_ONCE;
        /** The window's configuration, and whether a change of it relaunches. */
        int config;
        boolean relaunches;
        boolean configured = true;
        /** What the window was asked for last, and how often. */
        int windowShape;
        int asks;

        Act start(String name) {
            Act a = new Act(name);
            stack.add(a);
            reconcile();
            return a;
        }

        void finish(Act a) {
            a.life.finish();
            reconcile();
        }

        void reconcile() {
            next = lifecycle.reconcile(() -> new ArrayList<>(stack), window, closing, now);
        }

        void window(Window w) {
            window = w;
            reconcile();
        }

        /** Runs the app's main thread until it has nothing left to do. */
        void run() {
            while (!app.isEmpty()) {
                app.poll().run();
            }
        }

        /** Lets time pass, with the timers the reconciler asked for. */
        void pass(long ms) {
            long end = now + ms;
            while (next <= end) {
                now = Math.max(now, next);
                reconcile();
            }
            now = end;
        }

        private void call(Act a, String callback) {
            log.add(a.name + "." + callback);
        }

        private void report(Act a, State s) {
            if (reports == Reports.NEVER) {
                return;
            }
            for (int i = reports == Reports.TWICE ? 2 : 1; i > 0; i--) {
                a.life.report(s, now);
                reconcile();
            }
        }

        /** Takes the activity there as TransactionExecutor does, step by step. */
        private void go(Act a, int to) {
            if (a.real == 0) {
                check(false, a.name + ": the app does not have it");
                return;
            }
            while (a.real < to) {
                call(a, ++a.real == 2 ? "start" : "resume");
            }
            while (a.real > to) {
                call(a, a.real-- == 3 ? "pause" : "stop");
            }
        }

        private void end(Act a, boolean resume) {
            go(a, resume ? 3 : 2);
            report(a, resume ? State.RESUMED : State.PAUSED);
            if (resume) {
                app.add(() -> {
                    a.life.idle();
                    reconcile();
                });
            }
        }

        @Override
        public ActivityLife life(Act a) {
            return a.life;
        }

        @Override
        public boolean opaque(Act a) {
            return a.opaque;
        }

        @Override
        public boolean held(Act a) {
            return a.held;
        }

        @Override
        public boolean leave(Act a) {
            if (a.noHistory) {
                a.life.finish();
            }
            return a.noHistory;
        }

        @Override
        public boolean shapesWindow(Act a) {
            return a.opaque || a.shape != 0;
        }

        /** The window gets another shape, and with it another configuration. */
        private void shape(int wanted) {
            asks++;
            if (windowShape != wanted) {
                windowShape = wanted;
                config++;
            }
        }

        @Override
        public long prepare(Act a, long at) {
            int wanted = lifecycle.shaping(stack).shape;
            if (a.life.state() != State.INITIALIZING) {
                if (windowShape != wanted) {
                    shape(wanted);
                }
                return 0;
            }
            if (!a.asked) {
                a.asked = true;
                a.until = configured ? 0 : at + 2000;
                shape(wanted);
            }
            return at >= a.until ? 0 : a.until;
        }

        @Override
        public long reshape(Act a, long at) {
            int wanted = lifecycle.shaping(stack).shape;
            if (windowShape == wanted) {
                return ActivityLife.NEVER;
            }
            if (at < a.reshapedAt + Lifecycle.RESHAPE_INTERVAL_MS) {
                return a.reshapedAt + Lifecycle.RESHAPE_INTERVAL_MS;
            }
            a.reshapedAt = at;
            shape(wanted);
            return ActivityLife.NEVER;
        }

        @Override
        public boolean launch(Act a, boolean resume) {
            a.config = config;
            app.add(() -> {
                check(a.real == 0, a.name + " is launched once");
                a.real = 1;
                call(a, "create");
                if (!resume) {
                    call(a, "start");
                    call(a, "resume");
                    call(a, "pause");
                    a.real = 2;
                }
                end(a, resume);
            });
            return true;
        }

        @Override
        public boolean resume(Act a) {
            int results = a.results;
            a.results = 0;
            app.add(() -> {
                for (int i = 0; i < results; i++) {
                    call(a, "result");
                }
                end(a, true);
            });
            return true;
        }

        @Override
        public boolean start(Act a) {
            app.add(() -> go(a, 2));
            return true;
        }

        @Override
        public boolean pause(Act a, boolean finishing, boolean userLeaving) {
            app.add(() -> {
                go(a, 2);
                report(a, State.PAUSED);
            });
            return true;
        }

        @Override
        public boolean stop(Act a) {
            app.add(() -> {
                go(a, 1);
                report(a, State.STOPPED);
            });
            return true;
        }

        @Override
        public boolean destroy(Act a, boolean finishing) {
            app.add(() -> {
                go(a, 1);
                call(a, "destroy");
                a.real = 0;
                // As ActivityThread: only a finishing one is reported.
                if (reports == Reports.NEVER || !finishing) {
                    return;
                }
                a.life.destroyed();
                stack.remove(a);
                reconcile();
            });
            return true;
        }

        @Override
        public void topResumed(Act a, boolean top) {
            app.add(() -> call(a, top ? "top" : "not-top"));
        }

        @Override
        public boolean configure(Act a, boolean resume) {
            if (a.config == config) {
                return false;
            }
            a.config = config;
            int c = config;
            if (!relaunches) {
                app.add(() -> call(a, "config" + c));
                return false;
            }
            app.add(() -> {
                check(a.real != 0, a.name + ": a relaunch of an activity it does not have");
                call(a, "relaunch" + c);
                a.real = 1;
                a.life.relaunched();
                if (!resume) {
                    a.real = 2;
                }
                end(a, resume);
            });
            return true;
        }

        @Override
        public void deliver(Act a) {
            for (; a.results > 0; a.results--) {
                app.add(() -> call(a, "result"));
            }
        }

        @Override
        public void gone(Act a) {
            a.life.destroyed();
            stack.remove(a);
            log.add(a.name + ".gone");
        }
    }

    private static Sim running(String... names) {
        Sim s = new Sim();
        for (String n : names) {
            s.start(n);
            s.run();
        }
        s.log.clear();
        return s;
    }

    private static void startAndFinish() {
        Sim s = new Sim();
        s.start("a");
        s.run();
        same(s.log, "a.create", "a.start", "a.resume", "a.top");
        Act b = s.start("b");
        s.run();
        same(s.log, "a.not-top", "a.pause", "b.create", "b.start", "b.resume", "b.top", "a.stop");
        s.stack.get(0).results = 1;
        s.finish(b);
        s.run();
        same(s.log, "b.not-top", "b.pause", "a.result", "a.start", "a.resume", "a.top", "b.stop",
                "b.destroy");
        check(s.stack.size() == 1 && s.next == ActivityLife.NEVER, "nothing left to wait for");
        s.finish(s.stack.get(0));
        s.run();
        same(s.log, "a.pause", "a.stop", "a.destroy");
        check(s.stack.isEmpty(), "the task is empty");
    }

    private static void translucent() {
        Sim s = running("a");
        Act b = new Act("b");
        b.opaque = false;
        s.stack.add(b);
        s.reconcile();
        s.run();
        s.pass(5000);
        s.run();
        same(s.log, "a.not-top", "a.pause", "b.create", "b.start", "b.resume", "b.top");
        // An opaque one over both stops both; without it the lower one shows again.
        Act c = s.start("c");
        s.run();
        same(s.log, "b.not-top", "b.pause", "c.create", "c.start", "c.resume", "c.top", "b.stop",
                "a.stop");
        s.finish(c);
        s.run();
        same(s.log, "c.not-top", "c.pause", "a.start", "b.start", "b.resume", "b.top", "c.stop",
                "c.destroy");
        check(s.stack.get(0).life.state() == State.PAUSED, "visible, not resumed");
    }

    private static void windowStates() {
        Sim s = running("a", "b");
        s.window(Window.VISIBLE);
        s.run();
        same(s.log, "b.not-top");
        s.window(Window.FOCUSED);
        s.run();
        same(s.log, "b.top");
        s.window(Window.MINIMIZED);
        s.run();
        same(s.log, "b.not-top", "b.pause", "b.stop");
        check(s.next == ActivityLife.NEVER, "a minimized window waits for nothing");
        // Restored, with a new size meanwhile: the stopped activity gets it now.
        s.config = 7;
        s.reconcile();
        s.run();
        same(s.log);
        s.window(Window.FOCUSED);
        s.run();
        same(s.log, "b.config7", "b.start", "b.resume", "b.top");
        // Minimized and restored before the app did anything.
        s.window(Window.MINIMIZED);
        s.window(Window.FOCUSED);
        s.run();
        same(s.log, "b.not-top", "b.pause", "b.resume", "b.top");
        // Minimized while the app starts: created, then stopped.
        Sim m = new Sim();
        m.window = Window.MINIMIZED;
        m.start("a");
        m.run();
        check(m.stack.get(0).life.state() == State.STOPPED, "created and stopped");
        m.log.clear();
        m.window(Window.VISIBLE);
        m.run();
        same(m.log, "a.start", "a.resume");
    }

    /** One that does not stay in the history goes when another covers it, not on minimizing. */
    private static void noHistory() {
        Sim s = running("a", "b");
        s.stack.get(1).noHistory = true;
        s.window(Window.MINIMIZED);
        s.run();
        same(s.log, "b.not-top", "b.pause", "b.stop");
        s.window(Window.FOCUSED);
        s.run();
        same(s.log, "b.start", "b.resume", "b.top");
        Act c = s.start("c");
        s.run();
        same(s.log, "b.not-top", "b.pause", "c.create", "c.start", "c.resume", "c.top", "b.stop",
                "b.destroy");
        s.finish(c);
        s.run();
        same(s.log, "c.not-top", "c.pause", "a.start", "a.resume", "a.top", "c.stop",
                "c.destroy");
    }

    private static void held() {
        Sim s = running("a");
        Act a = s.stack.get(0);
        a.held = true;
        s.reconcile();
        s.run();
        same(s.log, "a.not-top", "a.pause");
        a.results = 1;
        s.reconcile();
        s.run();
        same(s.log);
        a.held = false;
        s.reconcile();
        s.run();
        same(s.log, "a.result", "a.resume", "a.top");
        a.results = 2;
        s.reconcile();
        s.run();
        same(s.log, "a.result", "a.result");
    }

    private static void handoff() {
        // The browser takes the focus before sysd answered, the user comes back.
        Lifecycle.Handoff h = new Lifecycle.Handoff();
        h.window(Window.VISIBLE);
        check(!h.holds(), "not before it opened");
        h.opened();
        check(h.holds(), "paused");
        h.limit();
        check(h.holds(), "the limit is for a window that kept the focus");
        h.window(Window.MINIMIZED);
        h.window(Window.VISIBLE);
        check(h.holds(), "still in the browser");
        h.window(Window.FOCUSED);
        check(!h.holds(), "back in the app");
        // The window kept the focus, or never had it.
        Lifecycle.Handoff k = new Lifecycle.Handoff();
        k.opened();
        k.window(Window.FOCUSED);
        check(k.holds(), "it did not lose the focus yet");
        k.limit();
        check(!k.holds(), "resumed after the limit");
    }

    private static void silentApp() {
        // The app hangs: it reports nothing, and the next activity starts
        // after the pause limit.
        Sim s = running("a");
        s.reports = Reports.NEVER;
        Act b = s.start("b");
        check(b.life.state() == State.INITIALIZING, "the one in front pauses first");
        s.pass(Lifecycle.PAUSE_LIMIT_MS);
        check(b.life.state() == State.STARTED_LAUNCH, "then it is launched anyway");
        s.pass(60_000);
        check(b.life.state() == State.STARTED_LAUNCH && s.next == ActivityLife.NEVER, "a launch has no limit");
        // A finishing activity that is never destroyed is forgotten.
        Sim f = running("a", "b");
        f.reports = Reports.NEVER;
        f.finish(f.stack.get(1));
        f.pass(60_000);
        check(f.stack.size() == 1 || f.stack.get(0).life.state() == State.RESUMING,
                "the one below resumes");
        // The window closes: every activity is destroyed at once.
        Sim c = running("a", "b");
        c.reports = Reports.NEVER;
        c.closing = true;
        c.stack.forEach(a -> a.life.finish());
        c.reconcile();
        check(c.stack.stream().allMatch(a -> a.life.state() == State.FINISHING),
                "asked at once");
        c.pass(Lifecycle.DESTROY_LIMIT_MS);
        check(c.stack.isEmpty(), "and forgotten after the limit");
    }

    private static void neverIdle() {
        Sim s = running("a");
        Act b = s.start("b");
        // Runs until b resumed, without the idle that follows.
        while (b.life.state() != State.RESUMED) {
            s.app.poll().run();
        }
        s.app.removeIf(r -> true);
        s.log.clear();
        s.pass(Lifecycle.IDLE_LIMIT_MS - 1);
        s.run();
        check(!s.log.contains("a.stop"), "the covered one waits for the idle");
        s.pass(1);
        s.run();
        check(s.log.contains("a.stop"), "and stops after the limit: " + s.log);
    }

    private static void close() {
        Sim s = running("a", "b");
        s.closing = true;
        s.stack.forEach(a -> a.life.finish());
        s.reconcile();
        s.run();
        same(s.log, "b.pause", "b.stop", "b.destroy", "a.destroy");
        check(s.stack.isEmpty(), "all gone");
        // While an activity starts: its creation ends first.
        Sim l = running("a");
        Act b = l.start("b");
        l.closing = true;
        l.stack.forEach(a -> a.life.finish());
        l.reconcile();
        l.run();
        check(b.life.state() == State.DESTROYED && l.stack.isEmpty(), "the new one too");
        check(l.log.contains("b.gone") && !l.log.contains("b.create"),
                "it was not created: " + l.log);
    }

    private static void configurationDuringALaunch() {
        // The window changes after the launch went out and before the
        // activity resumed: it gets the change then.
        for (boolean relaunch : new boolean[] {false, true}) {
            Sim s = new Sim();
            s.relaunches = relaunch;
            s.start("a");
            s.config = 3;
            s.reconcile();
            check(s.app.size() == 1, "nothing but the launch goes out");
            s.run();
            if (relaunch) {
                same(s.log, "a.create", "a.start", "a.resume", "a.relaunch3", "a.start",
                        "a.resume", "a.top");
            } else {
                same(s.log, "a.create", "a.start", "a.resume", "a.config3", "a.top");
            }
        }
        // Two changes while one relaunch is under way: one more, with the last.
        Sim s = running("a");
        s.relaunches = true;
        s.config = 1;
        s.reconcile();
        s.config = 2;
        s.reconcile();
        s.config = 3;
        s.reconcile();
        s.run();
        check(s.log.contains("a.relaunch1") && !s.log.contains("a.relaunch2")
                && s.log.contains("a.relaunch3"), "relaunches: " + s.log);
        // The window does not answer: the launch goes on after the limit.
        Sim w = new Sim();
        w.configured = false;
        Act a = w.start("a");
        check(a.life.state() == State.INITIALIZING, "waits for the window");
        w.pass(2000);
        check(a.life.state() == State.STARTED_LAUNCH, "and goes on without it");
    }

    private static void orientation() {
        Sim s = running("a");
        Act a = s.stack.get(0);
        a.shape = 1;
        s.reconcile();
        s.run();
        same(s.log, "a.config1");
        // Another one on top that asks for nothing: the whole window, and
        // the letterbox again when it goes, before the first one resumes.
        Act b = s.start("b");
        s.run();
        check(s.windowShape == 0 && b.config == 2, "b has the whole window");
        s.log.clear();
        s.finish(b);
        s.run();
        check(s.windowShape == 1 && a.config == 3, "a has its shape again");
        check(s.log.indexOf("a.config3") < s.log.indexOf("a.resume"), "in order: " + s.log);
        // A translucent one without a wish leaves the window as it is.
        Act t = new Act("t");
        t.opaque = false;
        s.stack.add(t);
        s.reconcile();
        s.run();
        check(s.windowShape == 1, "still a's");
        t.shape = 2;
        s.reconcile();
        s.run();
        check(s.windowShape == 2, "the one on top decides when it asks");
        s.finish(t);
        s.run();
        check(s.windowShape == 1, "and a again");
        // Asking again and again: one change at once, then one per interval.
        s.pass(Lifecycle.RESHAPE_INTERVAL_MS);
        int asks = s.asks;
        for (int i = 0; i < 101; i++) {
            a.shape = a.shape == 1 ? 2 : 1;
            s.reconcile();
            s.run();
        }
        check(s.asks == asks + 1 && s.windowShape == 2, "one change: " + (s.asks - asks));
        a.shape = 1;
        s.reconcile();
        check(s.asks == asks + 1, "the next one waits");
        s.pass(Lifecycle.RESHAPE_INTERVAL_MS);
        s.run();
        check(s.asks == asks + 2 && s.windowShape == 1, "the last wish counts");
        check(s.next == ActivityLife.NEVER, "and nothing is left to do");
    }

    private static void releasedInstance() {
        Sim s = running("a", "b");
        Act a = s.stack.get(0);
        a.life.destroy(ActivityLife.NEVER, () -> s.destroy(a, false));
        a.life.destroyed();
        a.asked = false;
        s.reconcile();
        s.run();
        same(s.log, "a.destroy");
        check(s.stack.size() == 2 && a.life.state() == State.INITIALIZING, "it stays in its task");
        s.finish(s.stack.get(1));
        s.run();
        same(s.log, "b.not-top", "b.pause", "a.create", "a.start", "a.resume", "a.top", "b.stop",
                "b.destroy");
    }

    /** Random events with an app that answers at random times: never an illegal order. */
    private static void random() {
        for (int seed = 0; seed < 3000; seed++) {
            Random r = new Random(seed);
            Sim s = new Sim();
            s.reports = r.nextInt(3) == 0 ? Reports.TWICE : Reports.AT_ONCE;
            s.configured = r.nextBoolean();
            int failures = sFailures;
            s.start("0");
            for (int i = 1; i < 40; i++) {
                switch (r.nextInt(9)) {
                    case 8:
                        if (!s.stack.isEmpty()) {
                            s.stack.get(r.nextInt(s.stack.size())).shape = r.nextInt(3);
                            s.reconcile();
                        }
                        break;
                    case 0:
                        Act n = new Act("" + i);
                        n.opaque = r.nextInt(3) != 0;
                        s.stack.add(n);
                        s.reconcile();
                        break;
                    case 1:
                        if (!s.stack.isEmpty()) {
                            s.finish(s.stack.get(r.nextInt(s.stack.size())));
                        }
                        break;
                    case 2:
                        s.window(Window.values()[r.nextInt(3)]);
                        break;
                    case 3:
                        s.relaunches = r.nextBoolean();
                        s.config++;
                        s.reconcile();
                        break;
                    case 4:
                        if (!s.stack.isEmpty()) {
                            Act h = s.stack.get(r.nextInt(s.stack.size()));
                            h.held = !h.held;
                            s.reconcile();
                        }
                        break;
                    case 5:
                        s.pass(r.nextInt(3000));
                        break;
                    default:
                        for (int k = r.nextInt(4); k > 0 && !s.app.isEmpty(); k--) {
                            s.app.poll().run();
                        }
                        break;
                }
                int resumed = 0;
                for (Act a : s.stack) {
                    resumed += a.real == 3 ? 1 : 0;
                }
                // A pause that is late lets the next one go before.
                check(resumed <= 1 || s.now > 1000 + Lifecycle.PAUSE_LIMIT_MS,
                        "one resumed activity");
            }
            // Everything settles in the state the rules ask for.
            s.window(Window.FOCUSED);
            for (int k = 0; k < 20; k++) {
                s.run();
                s.pass(3000);
            }
            Act top = s.stack.isEmpty() ? null : s.stack.get(s.stack.size() - 1);
            boolean covered = false;
            for (int i = s.stack.size() - 1; i >= 0; i--) {
                Act a = s.stack.get(i);
                int want = covered ? 1 : a == top && !a.held ? 3 : 2;
                boolean created = a.life.state() != State.INITIALIZING;
                check((a.real == want || (covered && !created && a.real == 0))
                        && !a.life.finishing() && (a.real < 2 || a.config == s.config),
                        "seed " + seed + ": " + a.name + " is " + a.real + " (" + a.life.state()
                                + "), wanted " + want);
                covered |= a.opaque;
            }
            if (sFailures > failures + 3) {
                System.out.println("  log of seed " + seed + ": " + s.log);
                return;
            }
        }
    }

    public static void main(String[] args) {
        startAndFinish();
        translucent();
        windowStates();
        held();
        noHistory();
        handoff();
        orientation();
        silentApp();
        neverIdle();
        close();
        configurationDuringALaunch();
        releasedInstance();
        random();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("LifecycleTest: ok");
    }
}
