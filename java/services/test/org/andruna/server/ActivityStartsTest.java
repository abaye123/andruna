package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

import org.andruna.server.ActivityStarts.Origin;
import org.andruna.server.ActivityStarts.Outcome;
import org.andruna.server.ActivityStarts.Request;

/**
 * Host test of {@link ActivityStarts}: each launch mode with each flag on
 * the same stack, then the cases with several tasks, packages, results and
 * documents. What is expected is what Android does. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class ActivityStartsTest {
    private static final String P = "org.example.app";
    private static final String Q = "org.example.other";
    private static final int NEW = ActivityStarts.FLAG_NEW_TASK;
    private static final int MULTIPLE = ActivityStarts.FLAG_MULTIPLE_TASK;
    private static final int TOP = ActivityStarts.FLAG_SINGLE_TOP;
    private static final int CLEAR_TOP = ActivityStarts.FLAG_CLEAR_TOP;
    private static final int CLEAR_TASK = ActivityStarts.FLAG_CLEAR_TASK;
    private static final int REORDER = ActivityStarts.FLAG_REORDER_TO_FRONT;
    private static final int RESET = ActivityStarts.FLAG_RESET_TASK_IF_NEEDED;
    private static final int DOCUMENT = ActivityStarts.FLAG_NEW_DOCUMENT;
    private static final String[] MODES =
            {"standard", "singleTop", "singleTask", "singleInstance", "perTask"};

    private static int sFailures;

    private static void same(String got, String want, String what) {
        if (!got.equals(want)) {
            sFailures++;
            System.out.println("FAIL " + what + "\n  wanted " + want + "\n  got    " + got);
        }
    }

    /** An activity: its class and a number. */
    private static final class Act {
        final String name;

        Act(String name) {
            this.name = name;
        }

        @Override
        public String toString() {
            return name;
        }
    }

    /** The tasks with what was started in them, and the last start's answer. */
    private static final class World {
        final Tasks<Act> tasks = new Tasks<>();
        final ActivityStarts<Act> starts = new ActivityStarts<>(tasks);
        final List<Act> all = new ArrayList<>();
        Outcome<Act> last;
        int document = ActivityStarts.DOCUMENT_NONE;
        Object data;

        Act start(String packageName, String cls, int mode, int flags, Act source, Act resultTo,
                String filter) {
            Tasks.Spec s = new Tasks.Spec(packageName, cls, packageName, mode, filter,
                    filter.equals("launcher"));
            last = starts.start(new Request<>(s, flags, document, data, source, resultTo, 7),
                    () -> {
                        int n = 1;
                        for (Act a : all) {
                            n += a.name.startsWith(cls + "#") ? 1 : 0;
                        }
                        Act a = new Act(cls + "#" + n);
                        all.add(a);
                        return a;
                    });
            return last.activity;
        }

        Act start(String cls, int mode, int flags, Act source) {
            return start(P, cls, mode, flags, source, null, cls);
        }

        /** The tasks, back to front, without what finishes; then what happened. */
        String told() {
            StringBuilder b = new StringBuilder();
            int task = 0;
            for (Act a : stack()) {
                if (tasks.idOf(a) != task) {
                    b.append(task == 0 ? "" : "| ");
                    task = tasks.idOf(a);
                }
                b.append(a).append(' ');
            }
            b.append("- ").append(last.result.name().toLowerCase(java.util.Locale.ROOT));
            if (last.newIntent) {
                b.append(", ").append(last.activity).append(" gets it");
            }
            if (last.resultCanceled) {
                b.append(", no result");
            }
            return b.toString();
        }

        private List<Act> stack() {
            List<Act> out = new ArrayList<>();
            for (String p : new String[] {P, Q}) {
                for (Act a : tasks.stack(p, 7, 1)) {
                    if (!tasks.isFinishing(a)) {
                        out.add(a);
                    }
                }
            }
            return out;
        }
    }

    /** A, B and C on one task, all standard but B, which has {@code mode}; C on top. */
    private static World stack(int mode) {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        Act b = w.start("B", 0, 0, a);
        w.start("C", 0, 0, b);
        // B is in the history as its manifest says.
        return mode == 0 ? w : withMode(mode);
    }

    private static World withMode(int mode) {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        // Into A's task whatever its mode: started for a result.
        Act b = w.start(P, "B", mode, 0, a, a, "B");
        w.start(P, "C", 0, 0, b, b, "C");
        return w;
    }

    /** What C's start of B with {@code flags} gives. */
    private static void row(int mode, int flags, String names, String want) {
        World w = stack(mode);
        w.start("B", mode, flags, w.last.activity);
        same(w.told(), want, MODES[mode] + " " + names);
    }

    /** What B's start of itself, on top, gives. */
    private static void onTop(int mode, int flags, String names, String want) {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        Act b = w.start(P, "B", mode, 0, a, a, "B");
        w.start("B", mode, flags, b);
        same(w.told(), want, "on top: " + MODES[mode] + " " + names);
    }

    public static void main(String[] args) {
        table();
        theActivityOnTop();
        tasks();
        otherPackages();
        results();
        documents();
        finishingCallers();
        background();
        home();
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("ActivityStartsTest ok");
    }

    private static void table() {
        String added = "A#1 B#1 C#1 B#2 - started";
        String fresh = "A#1 B#2 - started";
        String cleared = "A#1 B#1 - delivered_to_top, B#1 gets it";
        String moved = "A#1 C#1 B#1 - delivered_to_top, B#1 gets it";
        String alone = "B#2 - started";

        row(0, 0, "", added);
        row(0, NEW, "NEW_TASK", added);
        row(0, TOP, "SINGLE_TOP", added);
        row(0, CLEAR_TOP, "CLEAR_TOP", fresh);
        row(0, CLEAR_TOP | TOP, "CLEAR_TOP SINGLE_TOP", cleared);
        row(0, NEW | CLEAR_TOP, "NEW_TASK CLEAR_TOP", fresh);
        row(0, NEW | CLEAR_TASK, "NEW_TASK CLEAR_TASK", alone);
        row(0, CLEAR_TASK, "CLEAR_TASK alone means nothing", added);
        row(0, REORDER, "REORDER_TO_FRONT", moved);
        row(0, REORDER | CLEAR_TOP, "CLEAR_TOP wins over REORDER_TO_FRONT", fresh);
        row(0, NEW | MULTIPLE, "NEW_TASK MULTIPLE_TASK", "A#1 B#1 C#1 | B#2 - started");

        row(1, 0, "", added);
        row(1, NEW, "NEW_TASK", added);
        row(1, TOP, "SINGLE_TOP", added);
        row(1, CLEAR_TOP, "CLEAR_TOP", cleared);
        row(1, CLEAR_TOP | TOP, "CLEAR_TOP SINGLE_TOP", cleared);
        row(1, NEW | CLEAR_TASK, "NEW_TASK CLEAR_TASK", alone);
        row(1, REORDER, "REORDER_TO_FRONT", moved);

        row(2, 0, "", cleared);
        row(2, NEW, "NEW_TASK", cleared);
        row(2, TOP, "SINGLE_TOP", cleared);
        row(2, CLEAR_TOP, "CLEAR_TOP", cleared);
        row(2, NEW | CLEAR_TASK, "NEW_TASK CLEAR_TASK", alone);
        row(2, REORDER, "REORDER_TO_FRONT", cleared);
        row(2, NEW | MULTIPLE, "NEW_TASK MULTIPLE_TASK", cleared);

        row(3, 0, "", cleared);
        row(3, NEW, "NEW_TASK", cleared);
        row(3, TOP, "SINGLE_TOP", cleared);
        row(3, CLEAR_TOP, "CLEAR_TOP", cleared);
        row(3, NEW | CLEAR_TASK, "NEW_TASK CLEAR_TASK", alone);
        row(3, REORDER, "REORDER_TO_FRONT", cleared);

        // One instance at the root of each task: never above another activity.
        row(4, 0, "", "A#1 B#1 C#1 | B#2 - started");
        row(4, NEW | MULTIPLE, "NEW_TASK MULTIPLE_TASK", "A#1 B#1 C#1 | B#2 - started");
    }

    private static void theActivityOnTop() {
        String again = "A#1 B#1 B#2 - started";
        String takes = "A#1 B#1 - delivered_to_top, B#1 gets it";
        onTop(0, 0, "", again);
        onTop(0, TOP, "SINGLE_TOP", takes);
        onTop(0, NEW | TOP, "NEW_TASK SINGLE_TOP", takes);
        onTop(0, CLEAR_TOP, "CLEAR_TOP", "A#1 B#2 - started");
        onTop(0, REORDER, "REORDER_TO_FRONT", takes);
        onTop(1, 0, "", takes);
        onTop(1, NEW, "NEW_TASK", takes);
        onTop(2, 0, "", takes);
        onTop(3, 0, "", takes);
    }

    private static void tasks() {
        // The launcher again: the task as it is, nothing new.
        World w = new World();
        Act home = w.start(P, "Home", 0, NEW, null, null, "launcher");
        w.start("Detail", 0, 0, home);
        w.start(P, "Home", 0, NEW, null, null, "launcher");
        same(w.told(), "Home#1 Detail#1 - delivered_to_top", "the launcher again");
        // Another intent for the same screen (a notification): on top.
        w.start(P, "Home", 0, NEW, null, null, "mail 7");
        same(w.told(), "Home#1 Detail#1 Home#2 - started", "another intent for the root's class");
        // With the launcher's reset flag the task only comes forward.
        w.start(P, "Settings", 0, NEW | RESET, null, null, "launcher");
        same(w.told(), "Home#1 Detail#1 Home#2 - delivered_to_top", "reset");

        // A splash that finished is still what the task was started with.
        w = new World();
        Act splash = w.start(P, "Splash", 0, NEW, null, null, "launcher");
        w.start("Home", 0, 0, splash);
        w.tasks.finish(splash);
        w.start(P, "Splash", 0, NEW, null, null, "launcher");
        same(w.told(), "Home#1 - delivered_to_top", "no second splash");

        // singleInstance: a task of its own, which nothing joins.
        w = new World();
        Act a = w.start("A", 0, NEW, null);
        Act call = w.start("Call", 3, 0, a);
        same(w.told(), "A#1 | Call#1 - started", "a task of its own");
        w.start("B", 0, 0, call);
        same(w.told(), "Call#1 | A#1 B#1 - started", "what it starts goes to the other task");
        w.start("Call", 3, 0, w.last.activity);
        same(w.told(), "A#1 B#1 | Call#1 - task_to_front, Call#1 gets it", "the one instance");

        // singleTask in another app's hands: its task comes with all it had.
        w = new World();
        a = w.start("A", 0, NEW, null);
        w.start("B", 0, 0, a);
        Act other = w.start(Q, "X", 0, NEW, null, null, "x");
        w.start(P, "A", 2, 0, other, null, "a");
        same(w.told(), "A#1 X#1 - task_to_front, A#1 gets it".replace("A#1 X#1", "A#1 | X#1"),
                "the task of another package comes to the front, cleared");
        same(w.last.finished.toString(), "[B#1]", "what was above it finishes");

        // One instance per task: the root gets the intent.
        w = new World();
        a = w.start("Note", 4, NEW, null);
        w.start("B", 0, 0, a);
        w.start("Note", 4, 0, w.last.activity);
        same(w.told(), "Note#1 - delivered_to_top, Note#1 gets it", "the root of this task");
        w.start("Note", 4, NEW | MULTIPLE, w.last.activity);
        same(w.told(), "Note#1 | Note#2 - started", "another task on request");
    }

    private static void otherPackages() {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        Act pick = w.start(Q, "Pick", 0, 0, a, a, "pick");
        same("" + (w.tasks.idOf(pick) == w.tasks.idOf(a)), "true", "joins the caller's task");
        Act next = w.start(Q, "Pick", 0, NEW, pick, null, "pick");
        same("" + (w.tasks.idOf(next) == w.tasks.idOf(a)), "false", "NEW_TASK leaves it");
    }

    private static void results() {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        w.start(P, "B", 0, NEW, a, a, "b");
        same(w.told(), "A#1 B#1 - started, no result", "no result across tasks");

        // singleTop does not swallow a start that wants a result.
        w = new World();
        a = w.start("A", 1, NEW, null);
        w.start(P, "A", 1, 0, a, a, "a");
        same(w.told(), "A#1 A#2 - started", "a result needs an instance");

        // singleTask for a result: in the caller's task, not in its own.
        w = new World();
        w.start("Main", 2, NEW, null);
        Act x = w.start(Q, "X", 0, NEW, null, null, "x");
        Act main = w.start(P, "Main", 2, 0, x, x, "main");
        same("" + (w.tasks.idOf(main) == w.tasks.idOf(x)), "true", "for a result");
    }

    private static void documents() {
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        w.data = "one";
        w.start("Doc", 0, DOCUMENT, a);
        same(w.told(), "A#1 | Doc#1 - started", "a document has a task of its own");
        w.data = "two";
        w.start("Doc", 0, DOCUMENT, a);
        same(w.told(), "A#1 | Doc#1 | Doc#2 - started", "another document, another task");
        w.data = "one";
        w.start("Doc", 0, DOCUMENT, a);
        same(w.told(), "A#1 | Doc#2 | Doc#1 - task_to_front, Doc#1 gets it", "the open one");
        w.document = ActivityStarts.DOCUMENT_ALWAYS;
        w.start("Doc", 0, 0, a);
        same(w.told(), "A#1 | Doc#2 | Doc#1 | Doc#3 - started", "always a new one");
        w.document = ActivityStarts.DOCUMENT_NEVER;
        w.start("B", 0, NEW | MULTIPLE, a);
        same(w.told(), "Doc#2 | Doc#1 | Doc#3 | A#1 B#1 - started", "never a second task");
        w.document = ActivityStarts.DOCUMENT_INTO_EXISTING;
        w.start(P, "Doc", 0, 0, a, a, "doc");
        same(w.told(), "Doc#2 | Doc#1 | Doc#3 | A#1 B#1 Doc#4 - started",
                "a result keeps it in the caller's task");
    }

    private static void finishingCallers() {
        // finish(), then startActivity() in the last activity: a new task.
        World w = new World();
        Act a = w.start("A", 0, NEW, null);
        int task = w.tasks.idOf(a);
        w.tasks.finish(a);
        w.start("B", 0, 0, a);
        same(w.told() + " " + (w.tasks.idOf(w.last.activity) != task), "B#1 - started true",
                "a new task after the last activity finished");
        // With one below: that one's task.
        Act b = w.last.activity;
        Act login = w.start("Login", 0, 0, b);
        w.tasks.finish(login);
        w.start("C", 0, 0, login);
        same(w.told(), "B#1 C#1 - started", "on top of what is left");
    }

    private static void background() {
        allowed(Origin.APP, false, false, false, false, "an app behind");
        allowed(Origin.APP, true, false, false, true, "a visible app");
        allowed(Origin.APP, false, true, false, false, "only pending intents have a creator");
        allowed(Origin.APP, false, false, true, true, "into its own window behind");
        allowed(Origin.PENDING_INTENT, false, false, false, false, "nobody sees either app");
        allowed(Origin.PENDING_INTENT, true, false, false, true, "a visible sender");
        allowed(Origin.PENDING_INTENT, false, true, false, true, "a visible creator");
        allowed(Origin.USER, false, false, false, true, "the user");
    }

    private static void allowed(Origin origin, boolean caller, boolean creator, boolean ownTask,
            boolean want, String what) {
        same("" + ActivityStarts.allowed(origin, caller, creator, ownTask), "" + want, what);
    }

    /** The home screen (ADR 0233): what a launcher's filter takes, and nothing else. */
    private static void home() {
        String main = ActivityStarts.ACTION_MAIN;
        String home = ActivityStarts.CATEGORY_HOME;
        String def = ActivityStarts.CATEGORY_DEFAULT;
        home(main, List.of(home), false, true, "MAIN in HOME, as apps go home on Back");
        home(main, List.of(home, def), false, true, "with DEFAULT, which startActivity adds");
        home(main, List.of(def, home), false, true, "in any order");
        home(main, List.of(home), true, false, "data, a type or a named app");
        home(main, List.of(home, "android.intent.category.BROWSABLE"), false, false,
                "a category no launcher has");
        home(main, List.of(def), false, false, "MAIN without HOME");
        home(main, List.of("android.intent.category.LAUNCHER"), false, false,
                "an app's own launcher activity");
        home(main, List.of(), false, false, "no categories");
        home(main, null, false, false, "no categories at all");
        home("android.intent.action.VIEW", List.of(home), false, false, "another action");
        home(null, List.of(home), false, false, "no action");
    }

    private static void home(String action, List<String> categories, boolean other, boolean want,
            String what) {
        same("" + ActivityStarts.home(action, categories, other), "" + want, "home: " + what);
    }
}
