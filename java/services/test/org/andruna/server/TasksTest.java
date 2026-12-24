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

    private static Tasks.Spec spec(String packageName, String a, String affinity,
            boolean launcher) {
        return new Tasks.Spec(packageName, a, affinity, ActivityStarts.STANDARD, a, launcher);
    }

    /** {@code a} on the process's front task, or on a new one; returns what was on top. */
    private static String push(Tasks<String> t, String packageName, int pid, String a,
            String affinity, boolean launcher) {
        String top = t.top(packageName, pid, 1);
        Tasks.Spec s = spec(packageName, a, affinity, launcher);
        t.add(top != null ? t.taskOf(top) : t.create(s, null), a, s, pid);
        return top;
    }

    private static String push(Tasks<String> t, String a) {
        return push(t, P, 7, a, P, false);
    }

    private static String launch(Tasks<String> t, String a) {
        return push(t, P, 7, a, P, true);
    }

    public static void main(String[] args) {
        backReturnsToTheOneBelow();
        aFinishedMiddleIsSkipped();
        aSplashLeavesTheNextAsRoot();
        finishThenStart();
        severalAtOnce();
        processes();
        otherPackages();
        otherProcesses();
        severalTasks();
        up();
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
        check(t.running(P, 7, 1) && t.finishing(P, 7, 1), "detail is not destroyed yet");
        t.remove("detail");
        check(!t.finishing(P, 7, 1), "detail is gone");
        same(t.idOf("detail"), Tasks.INVALID_TASK, "no task any more");
        same(t.finish("home"), null, "nothing below the root");
        check(!t.running(P, 7, 1) && t.finishing(P, 7, 1), "the last one finishes");
        t.remove("home");
        check(!t.finishing(P, 7, 1), "empty");
        same(t.top(P, 7, 1), null, "no top");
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
        check(t.running(P, 7, 1) && t.finishing(P, 7, 1), "b runs, a is being destroyed");
        t.remove("a");
        check(t.running(P, 7, 1) && !t.finishing(P, 7, 1), "b stays");
        same(t.top(P, 7, 1), "b", "b is on top");
    }

    private static void severalAtOnce() {
        Tasks<String> t = new Tasks<>();
        launch(t, "a");
        push(t, "b");
        push(t, "c");
        t.finish("b");
        same(t.finishTask("a"), List.of("c", "a"), "the whole task, top first");
        check(!t.running(P, 7, 1), "nothing left");
        same(t.finishTask("nobody"), List.of(), "no task");

        Tasks<String> u = new Tasks<>();
        launch(u, "a");
        push(u, P, 7, "x", "other", false);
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
        same(push(t, P, 8, "new", P, true), null, "nothing of the dead process is paused");
        check(t.isRoot("new"), "a task of its own");
        push(t, "org.example.other", 9, "other", null, true);
        same(t.processDied(7), List.of("old", "old2"), "its activities");
        check(!t.running(P, 7, 1) && t.running(P, 8, 1), "only that process");
        same(t.top("org.example.other", 9, 1), "other", "other packages stay");

        // Those that wait to be started again stay, up to one that is gone.
        Tasks<String> u = new Tasks<>();
        launch(u, "below");
        push(u, "gone");
        push(u, "next");
        push(u, "top");
        java.util.List<String> asked = new java.util.ArrayList<>();
        same(u.processDied(7, a -> asked.add(a) && !a.equals("gone")), List.of("below", "gone"),
                "the rest of the process");
        same(asked, List.of("top", "next", "gone"), "from the front on");
        check(!u.running(P, 7, 1) && u.taskOf("top") != null, "they have no process");
        u.attached("top", 8);
        check(u.running(P, 8, 1), "until the next one");

        // One that is gone in the front task ends it for the tasks behind.
        Tasks<String> two = new Tasks<>();
        launch(two, "covered");
        Tasks.Spec seen = spec(P, "seen", null, true);
        two.add(two.create(seen, null), "seen", seen, 7);
        same(two.processDied(7, a -> !a.equals("seen")), List.of("covered", "seen"),
                "nothing comes back behind it");
        // One that finishes does not.
        Tasks<String> fin = new Tasks<>();
        launch(fin, "started");
        Tasks.Spec helper = spec(P, "helper", null, true);
        fin.add(fin.create(helper, null), "helper", helper, 7);
        fin.finish("helper");
        same(fin.processDied(7, a -> true), List.of("helper"), "the one behind comes back");
        check(fin.taskOf("started") != null, "it stays");
        // Nor one that another process's activity covers.
        Tasks<String> web = new Tasks<>();
        launch(web, "parent");
        web.add(web.taskOf("parent"), "child", spec(P, "child", null, false), 9);
        same(web.processDied(7, a -> true), List.of("parent"), "the user sees another one");
        same(web.top(P, 9, 1), "child", "which stays");
    }

    private static final String Q = "org.example.picker";

    private static void otherPackages() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        Tasks.Spec pick = spec(Q, "pick", Q, false);
        t.add(t.taskOf("home"), "pick", pick, Tasks.NO_PROCESS);
        check(t.underAnotherWindow("home"), "home is paused below the other package's");
        check(!t.underAnotherWindow("pick"), "nothing is above that one");
        same(t.stack(P, 7, 1), List.of("home"), "its window has its own activities only");
        same(t.stack(Q, 9, 1), List.of(), "not attached yet");
        t.attached("pick", 9);
        same(t.stack(Q, 9, 1), List.of("pick"), "the other window");
        same(t.back("pick"), Tasks.Back.FINISH, "Back there finishes it");
        same(t.finish("pick"), "home", "and goes back to the caller");
        check(!t.underAnotherWindow("home"), "home is not covered any more");
        t.remove("pick");

        // The caller's window closes: what it asked for closes with it.
        t.add(t.taskOf("home"), "pick2", pick, 9);
        launch(t, "home2");
        same(t.finishWindow(7, 1), List.of("home2", "pick2", "home"), "the whole task");

        // The other window closes: only its part.
        Tasks<String> u = new Tasks<>();
        launch(u, "home");
        u.add(u.taskOf("home"), "pick", pick, 9);
        same(u.finishWindow(9, 1), List.of("pick"), "the caller stays");
        same(u.top(P, 7, 1), "home", "and is on top");

        // The caller's process dies: the other's activity stays alone.
        u.add(u.taskOf("home"), "pick3", pick, 9);
        same(u.processDied(7), List.of("home"), "only that process's");
        check(u.isRoot("pick3"), "now the root: the one being destroyed does not count");
    }

    /** Activities of one package in two processes, each with its window (ADR 0262). */
    private static void otherProcesses() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        Tasks.Spec mail = spec(P, "mail", P, false);
        t.add(t.taskOf("home"), "mail", mail, Tasks.NO_PROCESS);
        t.attached("mail", 9);
        check(t.underAnotherWindow("home"), "home is paused below the other process's");
        same(t.stack(P, 7, 1), List.of("home"), "its window has its own activities only");
        same(t.stack(P, 9, 1), List.of("mail"), "and the other window the other's");
        same(t.front(P), "mail", "the one on top is in front");
        same(t.front(Q), null, "no other package's");
        check(!t.isRoot("mail"), "one task");
        same(t.shownBy("home"), List.of("home", "mail"), "both windows go to the back");
        same(t.shownBy("mail"), List.of("mail", "home"), "from either");
        Tasks.Spec doc = spec(P, "doc", "docs", false);
        t.add(t.create(doc, null), "doc", doc, 9);
        same(t.shownBy("home"), List.of("home"), "not a window that shows another task");
        same(t.shownBy("doc"), List.of("doc"), "nor that task's other windows");
        t.moveToWindow("doc", 2);
        same(t.shownBy("home"), List.of("home", "mail"),
                "a task in another window of the process hides nothing");
        t.finish("doc");
        t.remove("doc");

        // The first process shows one more, above the other window's.
        t.add(t.taskOf("home"), "home2", spec(P, "home2", P, false), 7);
        check(t.underAnotherWindow("mail"), "the other window is covered now");
        same(t.front(P), "home2", "in front");
        same(t.finish("home2"), "mail", "back in the other window");
        t.remove("home2");

        // The other window closes, or its process dies: home comes back.
        same(t.finishWindow(9, 1), List.of("mail"), "only its part");
        check(!t.underAnotherWindow("home"), "home is not covered any more");
        same(t.front(P), "home", "and in front");
        t.remove("mail");
        t.add(t.taskOf("home"), "mail2", mail, 9);
        same(t.processDied(9), List.of("mail2"), "only that process's");
        same(t.front(P), "home", "the first process goes on");
    }

    private static void severalTasks() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        Tasks.Spec doc = spec(P, "doc", "docs", false);
        Tasks.Task<String> second = t.create(doc, null);
        t.add(second, "doc", doc, 7);
        same(t.top(P, 7, 1), "doc", "the new task is in front");
        same(t.stack(P, 7, 1), List.of("home", "doc"), "one window, the front task on top");
        check(t.isRoot("home") && t.isRoot("doc"), "two roots");
        check(t.toFront(t.taskOf("home")), "moved");
        check(!t.toFront(t.taskOf("home")), "there already");
        same(t.top(P, 7, 1), "home", "now home is in front");
        same(t.find(spec(P, "x", "docs", false), null), second, "by affinity");
        same(t.find(spec(P, "x", null, false), null), null, "none for no affinity");
        same(t.find(spec(Q, "x", "docs", false), null), null, "affinities stay in a package");
        same(t.find(spec(P, "doc", "docs", false), "data"), null, "a document has its own");
        Tasks.Task<String> first = t.taskOf("home");
        same(t.ofPackages(List.of(P)), List.of(first, second), "the front one first");
        same(t.ofPackages(List.of(Q)), List.of(), "only one's own");
        same(first.root(), "home", "its root");
        same(first.size(), 1, "one activity");
        same(t.finish("home"), null, "the last of its task");
        same(t.top(P, 7, 1), "doc", "the other task shows again");
        same(t.ofPackages(List.of(P)), List.of(second), "a finished one is gone");
        same(first.size(), 0, "nothing in it");
        same(first.root(), null, "no root");
    }

    private static void up() {
        Tasks<String> t = new Tasks<>();
        launch(t, "home");
        push(t, "list");
        push(t, "login");
        push(t, "detail");
        t.finish("login");
        same(t.below("detail"), List.of("list", "home"), "below, nearest first, not finishing");
        same(t.below("home"), List.of(), "nothing below the root");
        same(t.finishDownTo("detail", "home"), List.of("detail", "list"),
                "down to the parent, which stays; the finishing one skipped");
        check(t.isTop("home"), "the parent is on top");
        same(t.finishDownTo("home", null), List.of("home"), "without a parent: the root alone");
        same(t.finishDownTo("nobody", null), List.of(), "no task");

        Tasks<String> u = new Tasks<>();
        launch(u, "main");
        push(u, "child");
        check(!u.shouldUpRecreate("child", P), "the task's own affinity");
        check(u.shouldUpRecreate("child", "elsewhere"), "another affinity");
        check(u.shouldUpRecreate("child", null), "no affinity");
        // Started into another package's task: that task's affinity is not its own.
        u.add(u.taskOf("child"), "share", spec(Q, "share", Q, false), 8);
        check(u.shouldUpRecreate("share", Q), "in another package's task");
        check(!u.shouldUpRecreate("nobody", P), "an unknown activity");
        // A task without an affinity.
        Tasks<String> w = new Tasks<>();
        push(w, P, 7, "bare", null, true);
        check(w.shouldUpRecreate("bare", P), "a task without an affinity");

        // The root of a document's task: what is behind it decides.
        Tasks<String> d = new Tasks<>();
        launch(d, "inbox");
        Tasks.Spec doc = spec(P, "doc", P, false);
        Tasks.Task<String> task = d.create(doc, "data");
        d.add(task, "doc", doc, 7);
        check(!d.shouldUpRecreate("doc", P), "the app's own task is behind");
        d.finish("inbox");
        check(d.shouldUpRecreate("doc", P), "nothing behind it");
        Tasks<String> e = new Tasks<>();
        push(e, Q, 8, "other", Q, true);
        Tasks.Task<String> task2 = e.create(doc, "data");
        e.add(task2, "doc", doc, 7);
        check(e.shouldUpRecreate("doc", P), "another app behind it");
        push(e, "page");
        check(!e.shouldUpRecreate("page", P), "not the root of the document");
    }
}
