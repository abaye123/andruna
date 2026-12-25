package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;

/**
 * Host test of {@link AppWindows} with {@link ActivityStarts} and
 * {@link Tasks}: which window each combination of launch mode, flags and
 * affinity shows in, with several windows per app and with one, and what
 * closing, limits and windows that do not come leave; and of
 * {@link TaskTitles}. Run by {@code python java/services/build.py --test}.
 */
public final class AppWindowsTest {
    private static final String P = "org.example.app";
    private static final int PID = 7;
    private static final int NEW = ActivityStarts.FLAG_NEW_TASK;
    private static final int DOCUMENT = ActivityStarts.FLAG_NEW_DOCUMENT;
    private static final int MULTIPLE = ActivityStarts.FLAG_MULTIPLE_TASK;
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (!Objects.equals(got, want)) {
            sFailures++;
            System.out.println("FAIL " + what + "\n  wanted " + want + "\n  got    " + got);
        }
    }

    /** One app process whose starts go the way ActivityTaskManagerService takes them. */
    private static final class World {
        final Tasks<String> tasks = new Tasks<>();
        final ActivityStarts<String> starts = new ActivityStarts<>(tasks);
        final AppWindows windows = new AppWindows();
        final boolean several;
        final List<Integer> asked = new ArrayList<>();
        String affinity = P;
        int documentMode = ActivityStarts.DOCUMENT_NONE;
        boolean opaque = true;
        private int mCount;

        World(boolean several) {
            this.several = several;
            windows.first(PID);
        }

        String start(String cls, int mode, int flags, String data, String source) {
            Tasks.Spec s = new Tasks.Spec(P, cls, affinity, mode, cls + data, false);
            ActivityStarts.Outcome<String> out = starts.start(
                    new ActivityStarts.Request<>(s, flags, documentMode, data, source, null, PID),
                    () -> cls + ++mCount);
            if (out.result == ActivityStarts.Result.STARTED) {
                String a = out.activity;
                tasks.moveToWindow(a, AppWindows.NONE);
                AppWindows.Choice c = windows.choose(PID,
                        tasks.windowOfTask(a, PID, w -> windows.usable(PID, w)), several, opaque,
                        source != null ? windowOf(source) : AppWindows.NONE,
                        tasks.frontWindow(PID), w -> tasks.running(P, PID, w));
                tasks.moveToWindow(a, c.window);
                if (c.open) {
                    asked.add(c.window);
                }
            }
            return out.activity;
        }

        int windowOf(String a) {
            for (int w = 1; w < 20; w++) {
                if (tasks.stack(P, PID, w).contains(a)) {
                    return w;
                }
            }
            return 0;
        }

        /** The windows and what they show, bottom to top. */
        String told() {
            StringBuilder b = new StringBuilder();
            for (int w = 1; w < 20; w++) {
                List<String> l = new ArrayList<>(tasks.stack(P, PID, w));
                l.removeIf(tasks::isFinishing);
                if (!l.isEmpty()) {
                    b.append(b.length() == 0 ? "" : " ").append(w).append(l);
                }
            }
            return b.toString();
        }
    }

    /** A home screen, then the start; what the windows show with several and with one. */
    private static void choice(String what, int mode, int documentMode, int flags,
            String affinity, String several, String one) {
        for (boolean s : new boolean[] {true, false}) {
            World w = new World(s);
            String home = w.start("Home", 0, NEW, null, null);
            w.affinity = affinity;
            w.documentMode = documentMode;
            w.start("Doc", mode, flags, "a", home);
            same(w.told(), s ? several : one, what + (s ? ", several" : ", one"));
        }
    }

    private static void combinations() {
        String two = "1[Home1] 2[Doc2]";
        String shared = "1[Home1, Doc2]";
        choice("standard", 0, 0, 0, P, shared, shared);
        choice("singleTop", 1, 0, 0, P, shared, shared);
        choice("new task, same affinity", 0, 0, NEW, P, shared, shared);
        choice("new task, other affinity", 0, 0, NEW, "other", two, shared);
        choice("new task, no affinity", 0, 0, NEW, null, two, shared);
        choice("other affinity alone", 0, 0, 0, "other", shared, shared);
        choice("multiple task", 0, 0, NEW | MULTIPLE, P, two, shared);
        choice("multiple task without new task", 0, 0, MULTIPLE, P, shared, shared);
        choice("new document", 0, 0, DOCUMENT, P, two, shared);
        choice("new document, multiple", 0, 0, DOCUMENT | MULTIPLE, P, two, shared);
        choice("intoExisting", 0, ActivityStarts.DOCUMENT_INTO_EXISTING, 0, P, two, shared);
        choice("always", 0, ActivityStarts.DOCUMENT_ALWAYS, 0, P, two, shared);
        // As ActivityStarter: never only takes MULTIPLE_TASK away.
        choice("never", 0, ActivityStarts.DOCUMENT_NEVER, DOCUMENT, P, two, shared);
        choice("never, multiple", 0, ActivityStarts.DOCUMENT_NEVER, NEW | MULTIPLE, P, shared,
                shared);
        choice("singleTask, same affinity", ActivityStarts.SINGLE_TASK, 0, 0, P, shared, shared);
        choice("singleTask, other affinity", ActivityStarts.SINGLE_TASK, 0, 0, "other", two,
                shared);
        choice("singleInstance", ActivityStarts.SINGLE_INSTANCE, 0, 0, P, two, shared);
    }

    private static void documents() {
        World w = new World(true);
        String home = w.start("Home", 0, NEW, null, null);
        String a = w.start("Doc", 0, DOCUMENT, "a", home);
        String b = w.start("Doc", 0, DOCUMENT, "b", home);
        same(w.told(), "1[Home1] 2[Doc2] 3[Doc3]", "a window for each document");
        same(w.start("Doc", 0, DOCUMENT, "a", home), w.tasks.top(P, PID, 2),
                "the same document again is in its window");
        same(w.asked, List.of(2, 3), "and no other window opens");
        String page = w.start("Page", 0, 0, null, b);
        same(w.windowOf(page), 3, "what a document starts is in its window");
        same(w.start("Doc", ActivityStarts.SINGLE_TASK, 0, null, page) != null, true, "started");
        // Closing one leaves the others.
        w.windows.close(PID, 3);
        same(w.windows.usable(PID, 3), false, "closing");
        same(w.windows.closing(PID, 3), true, "closing");
        same(w.windows.close(PID, 3), false, "once");
        for (String x : w.tasks.finishWindow(PID, 3)) {
            w.tasks.remove(x);
        }
        same(w.windows.giveUp(PID, 3), true, "gone");
        same(w.windows.giveUp(PID, 3), false, "once");
        same(w.windowOf(home) + " " + w.windowOf(w.tasks.top(P, PID, 2)), "1 2", "the others stay");
        String c = w.start("Doc", 0, DOCUMENT, "c", home);
        same(w.windowOf(c), 4, "a number is not used again");
    }

    private static void sharing() {
        World w = new World(true);
        String home = w.start("Home", 0, NEW, null, null);
        w.opaque = false;
        String step = w.start("Step", 0, DOCUMENT, "a", home);
        same(w.windowOf(step), 1, "a translucent task is over what started it");
        w.opaque = true;
        // The only window's last activity finishes: the next task takes it.
        World s = new World(true);
        String splash = s.start("Splash", 0, NEW, null, null);
        s.tasks.finish(splash);
        same(s.windowOf(s.start("Main", 0, DOCUMENT, "m", null)), 1, "an empty window is taken");
        same(s.asked, List.of(), "none opens");
    }

    private static void limits() {
        World w = new World(true);
        String home = w.start("Home", 0, NEW, null, null);
        for (int i = 2; i <= AppWindows.MAX; i++) {
            same(w.windowOf(w.start("Doc", 0, DOCUMENT, "d" + i, home)), i, "document " + i);
        }
        same(w.windowOf(w.start("Doc", 0, DOCUMENT, "more", home)), 1,
                "at the limit it shares the window it was started from");
        same(w.asked.size(), AppWindows.MAX - 1, "windows asked for");
    }

    private static void processes() {
        AppWindows w = new AppWindows();
        same(w.any(1) || w.usable(1) || w.has(1, 1), false, "no process");
        same(w.shared(1, 1, 1), AppWindows.NONE, "nor a window of it");
        w.first(1);
        w.first(2);
        AppWindows.Choice c = w.choose(1, 0, true, true, 1, 1, n -> true);
        same(c.window + " " + c.open + " " + w.opening(1, 2), "2 true true", "opens");
        same(w.opening(2, 2), false, "of that process only");
        same(w.opened(1, 2), true, "open");
        same(w.opened(1, 2), false, "once");
        same(w.opened(1, 9), false, "one nobody asked for");
        // The first one closes, the process keeps the second.
        w.giveUp(1, 1);
        same(w.usable(1) + " " + w.shared(1, 1, 0), "true 2", "the second one is left");
        w.giveUp(1, 2);
        same(w.any(1), false, "none left");
        w.first(1);
        c = w.choose(1, 0, true, true, 1, 1, n -> true);
        same(c.window, 3, "numbers go on after the process got a window again");
        // sysd closes a window itself only after the user closed it.
        w.first(3);
        c = w.choose(3, 0, true, true, 1, 1, n -> true);
        w.opened(3, c.window);
        same(w.closed(3, 1), false, "nobody closed it");
        w.close(3, 1);
        same(w.closed(3, 1) + " " + w.has(3, 1), "true false", "it did not finish in time");
        same(w.closed(3, 1), false, "once");
        w.close(3, 2);
        same(w.closed(3, 2) + " " + w.has(3, 2), "false true", "with the last the process ends");
        w.ended(1);
        same(w.any(1) + " " + w.any(2), "false true", "the end of one process");
        same(AppWindows.FIRST, ProcessRun.FIRST_WINDOW, "the first window");
    }

    private static void titles() {
        List<String> lines = new ArrayList<>();
        TaskTitles t = new TaskTitles(lines::add, Runnable::run);
        ProcessRun one = new ProcessRun(new ProcessKey(P, P), PID);
        ProcessRun two = one.inWindow(2);
        t.report(one, null, null);
        same(lines, List.of(), "the app's own title is not told");
        t.report(two, " \u05d0\nb ", () -> new byte[] {1, 2, 3});
        t.report(two, " \u05d0\nb ", () -> new byte[] {1, 2, 3});
        same(lines, List.of("task-title " + P + " " + P + " 7/2 d7900a62 AQID"), "once");
        t.report(two, "", null);
        same(lines.get(1), "task-title " + P + " " + P + " 7/2 - -", "the app's own again");
        t.report(two, "x".repeat(TaskTitles.MAX_LABEL + 9), () -> new byte[TaskTitles.MAX_ICON + 1]);
        same(lines.get(2), "task-title " + P + " " + P + " 7/2 "
                + "78".repeat(TaskTitles.MAX_LABEL) + " -", "limits");
        t.closed(two);
        t.report(two, null, null);
        same(lines.size(), 3, "a new window has the app's title");
        t.report(one, "a", null);
        t.ended(PID);
        t.report(one, "a", null);
        same(lines.size(), 5, "told again after the process ended");

        // Many changes: the icon of the last one is made, once, and nothing
        // is told of a window that went meanwhile.
        lines.clear();
        List<Runnable> later = new ArrayList<>();
        int[] made = {0};
        TaskTitles many = new TaskTitles(lines::add, later::add);
        for (int i = 0; i < 100; i++) {
            many.report(one, "t" + i, () -> {
                made[0]++;
                return new byte[] {1};
            });
        }
        many.report(two, "gone", null);
        many.closed(two);
        same(later.size(), 2, "one task for each window");
        later.forEach(Runnable::run);
        same(made[0], 1, "one icon made");
        same(lines, List.of("task-title " + P + " " + P + " 7 743939 AQ=="), "the last title");
        // A change while the icon is made is told after it.
        later.clear();
        lines.clear();
        many.report(one, "a", () -> {
            many.report(one, "b", null);
            return null;
        });
        later.get(0).run();
        same(lines.size(), 0, "not the older one");
        later.get(1).run();
        same(lines, List.of("task-title " + P + " " + P + " 7 62 -"), "the newer one");
    }

    /** A start and the end of a window that was empty a moment ago, in each order. */
    private static void startsAndEnds() {
        World w = new World(false);
        String first = w.start("A", ActivityStarts.STANDARD, NEW, "", null);
        w.tasks.finish(first);
        same(w.tasks.running(P, PID, 1), false, "the window is seen empty");
        String next = w.start("B", ActivityStarts.STANDARD, NEW, "", null);
        same(w.windowOf(next), 1, "a start comes into it before it is given up");
        same(w.windows.giveUpEmpty(PID, 1, n -> w.tasks.running(P, PID, n)), false, "it stays");
        same(w.windows.usable(PID, 1), true, "with the new activity");
        w.tasks.finish(next);
        same(w.windows.giveUpEmpty(PID, 1, n -> w.tasks.running(P, PID, n)), true, "it goes");
        same(w.windows.any(PID), false, "none is left");

        ProcessKey app = new ProcessKey(P, P);
        ProcessKey other = new ProcessKey(P, P + ":other");
        long before = w.windows.closes();
        same(w.windows.closedSince(app, before), false, "nothing closed");
        w.windows.userClosed(app);
        same(w.windows.closedSince(app, before), true, "closed after the start");
        same(w.windows.closedSince(other, before), false, "not of the other process");
        same(w.windows.closedSince(app, w.windows.closes()), false, "a start after the close");
    }

    public static void main(String[] args) {
        combinations();
        startsAndEnds();
        documents();
        sharing();
        limits();
        processes();
        titles();
        if (sFailures > 0) {
            System.out.println("AppWindowsTest: " + sFailures + " failures");
            System.exit(1);
        }
        System.out.println("AppWindowsTest: ok");
    }
}
