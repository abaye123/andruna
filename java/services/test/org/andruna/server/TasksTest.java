package org.andruna.server;

import java.util.List;
import java.util.Objects;

/**
 * Host test of {@link Tasks}: what resumes after a finish, which activity
 * is the root, what Back does, and what a finished or dead stack leaves.
 * Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class TasksTest {
    private static final String P = "org.example.app";
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void same(Object got, Object want, String what) {
        check(Objects.equals(got, want), what + ": " + got + ", not " + want);
    }

    private static String push(Tasks<String> t, String a) {
        return t.push(P, 7, a, a, P, false);
    }

    private static String launch(Tasks<String> t, String a) {
        return t.push(P, 7, a, a, P, true);
    }

    public static void main(String[] args) {
        backReturnsToTheOneBelow();
        aFinishedMiddleIsSkipped();
        aSplashLeavesTheNextAsRoot();
        finishThenStart();
        severalAtOnce();
        processes();
        launchModes();
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("TasksTest ok");
    }

    private static void backReturnsToTheOneBelow() {
        Tasks<String> t = new Tasks<>();
        same(launch(t, "home"), null, "nothing to pause for the first");
        check(t.isRoot("home") && t.isTop("home"), "alone: root and top");
        same(t.back("home"), Tasks.Back.TASK_TO_BACK, "Back at the launcher's root");
        same(push(t, "detail"), "home", "the one below is paused");
        check(!t.isRoot("detail") && t.isTop("detail"), "the second is not the root");
        same(t.idOf("detail"), t.idOf("home"), "one task");
        check(t.idOf("home") > 0, "task ids start at 1");
        same(t.back("detail"), Tasks.Back.FINISH, "Back above the root");
        same(t.back("home"), Tasks.Back.FINISH, "the root, but covered");
        same(t.finish("detail"), "home", "home resumes");
        same(t.finish("detail"), null, "finished only once");
        check(t.running(P, 7) && t.finishing(P, 7), "detail is not destroyed yet");
        t.remove("detail");
        check(!t.finishing(P, 7), "detail is gone");
        same(t.idOf("detail"), Tasks.INVALID_TASK, "no task any more");
        same(t.finish("home"), null, "nothing below the root");
        check(!t.running(P, 7) && t.finishing(P, 7), "the last one finishes");
        t.remove("home");
        check(!t.finishing(P, 7), "empty");
        same(t.top(P, 7), null, "no top");
        same(t.back("home"), Tasks.Back.FINISH, "an unknown activity");

        // Not started by the user: a pending intent's activity.
        push(t, "alarm");
        same(t.back("alarm"), Tasks.Back.FINISH, "a root without the launcher's intent");
    }

    private static void aFinishedMiddleIsSkipped() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        push(t, "login");
        push(t, "detail");
        same(t.finish("login"), null, "below another one: nothing resumes");
        same(t.finish("detail"), "home", "past the finishing one");
    }

    private static void aSplashLeavesTheNextAsRoot() {
        Tasks<String> t = new Tasks<>();
        launch(t, "splash");
        same(push(t, "home"), "splash", "the splash is paused");
        check(!t.isRoot("home"), "the splash is still there");
        same(t.finish("splash"), null, "home stays resumed");
        check(t.isRoot("home"), "home is the root while the splash is destroyed");
        same(t.back("home"), Tasks.Back.FINISH, "not the task's first activity");
    }

    private static void finishThenStart() {
        Tasks<String> t = new Tasks<>();
        launch(t, "a");
        int first = t.idOf("a");
        t.finish("a");
        same(push(t, "b"), null, "a finishing activity is not paused");
        check(t.idOf("b") != first && t.isRoot("b"), "a new task with b as its root");
        check(t.running(P, 7) && t.finishing(P, 7), "b runs, a is being destroyed");
        t.remove("a");
        check(t.running(P, 7) && !t.finishing(P, 7), "b stays");
        same(t.top(P, 7), "b", "b is on top");
    }

    private static void severalAtOnce() {
        Tasks<String> t = new Tasks<>();
        launch(t, "a");
        push(t, "b");
        push(t, "c");
        t.finish("b");
        same(t.finishTask("a"), List.of("c", "a"), "the whole task, top first");
        check(!t.running(P, 7), "nothing left");
        same(t.finishTask("nobody"), List.of(), "no task");

        Tasks<String> u = new Tasks<>();
        launch(u, "a");
        u.push(P, 7, "x", "x", "other", false);
        push(u, "b");
        push(u, "c");
        push(u, "d");
        same(u.finishAffinity("c"), List.of("c", "b"), "down to another affinity, not above");
        same(u.finish("d"), "x", "then the one of the other affinity");
        same(u.finishAffinity("nobody"), List.of(), "no task");
    }

    private static void processes() {
        Tasks<String> t = new Tasks<>();
        launch(t, "old");
        push(t, "old2");
        // The next process starts before the death of the last is known.
        same(t.push(P, 8, "new", "new", P, true), null, "nothing of the dead process is paused");
        check(t.isRoot("new"), "a task of its own");
        t.push("org.example.other", 9, "other", "other", null, true);
        same(t.processDied(7), List.of("old", "old2"), "its activities");
        check(!t.running(P, 7) && t.running(P, 8), "only that process");
        same(t.top("org.example.other", 9), "other", "other packages stay");
    }

    private static final int STANDARD = 0;
    private static final int SINGLE_TOP = 1;
    private static final int SINGLE_TASK = 2;
    private static final int SINGLE_INSTANCE = 3;
    private static final int FLAG_SINGLE_TOP = 0x20000000;
    private static final int FLAG_CLEAR_TOP = 0x04000000;

    /** home, login, page: a stack to start over. */
    private static Tasks<String> stack() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        push(t, "login");
        push(t, "page");
        return t;
    }

    private static void reuses(Tasks<String> t, String component, int mode, int flags,
            String activity, List<String> cleared, String what) {
        Tasks.Reuse<String> r = t.reuse(P, 7, component, mode, flags);
        same(r.activity, activity, what + ": the activity");
        same(r.cleared, cleared, what + ": cleared");
    }

    private static void launchModes() {
        Tasks<String> t = stack();
        reuses(t, "page", STANDARD, 0, null, List.of(), "standard is always new");
        reuses(t, "other", SINGLE_TASK, FLAG_CLEAR_TOP, null, List.of(), "none there yet");
        reuses(t, "page", SINGLE_TOP, 0, "page", List.of(), "singleTop on top");
        reuses(t, "login", SINGLE_TOP, 0, null, List.of(), "singleTop below another");
        reuses(t, "page", STANDARD, FLAG_SINGLE_TOP, "page", List.of(), "the flag alone");
        same(t.top(P, 7), "page", "nothing changed");

        reuses(t, "login", SINGLE_TASK, 0, "login", List.of("page"), "singleTask below");
        same(t.top(P, 7), "login", "it is on top now");
        check(t.finishing(P, 7), "page finishes");
        reuses(t, "login", SINGLE_TASK, 0, "login", List.of(), "singleTask on top");

        t = stack();
        reuses(t, "login", STANDARD, FLAG_CLEAR_TOP | FLAG_SINGLE_TOP, "login", List.of("page"),
                "a sign-in library's return");
        t = stack();
        reuses(t, "login", STANDARD, FLAG_CLEAR_TOP, null, List.of("page", "login"),
                "standard with clear top is created again");
        same(t.top(P, 7), "home", "the one below");
        t = stack();
        reuses(t, "home", SINGLE_TOP, FLAG_CLEAR_TOP, "home", List.of("page", "login"),
                "singleTop with clear top");

        t = stack();
        reuses(t, "login", SINGLE_INSTANCE, 0, "login", List.of(), "singleInstance");
        same(t.top(P, 7), "login", "moved to the top");
        same(t.finish("login"), "page", "the others stayed");

        t = stack();
        t.finish("page");
        reuses(t, "page", SINGLE_TOP, 0, null, List.of(), "a finishing one is not reused");
        reuses(new Tasks<>(), "home", SINGLE_TASK, 0, null, List.of(), "no task");
    }
}
