package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;

/**
 * The tasks and their back stacks: which activity is above which, what
 * shows again when one finishes, and what Back does at the root
 * (docs/plan/activity-process-model.md, stage 1).
 *
 * <p>A package's process has one task that takes its new activities (one
 * task window per package, ADR 0088). When everything in it finishes and
 * another activity starts before the window closed, that activity is the
 * root of a new task. An activity counts as finishing from
 * {@link #finish} on, and stays known until {@link #remove}.
 *
 * <p>Not thread-safe: {@link ActivityTaskManagerService} calls it under its
 * lock. Plain Java, so the host tests run it.
 *
 * @param <A> the activity, compared by identity
 */
final class Tasks<A> {
    /**
     * Back at the first screen of an app that the user started: true moves
     * the task to the back as Android does (the window is minimized and the
     * app stays); false finishes the activity, which closes the window.
     */
    static final boolean BACK_AT_ROOT_MOVES_TO_BACK = true;

    /** {@code Activity.isTaskRoot} and others read any negative id as "no task". */
    static final int INVALID_TASK = -1;

    /** What an unhandled Back does. */
    enum Back {
        /** The activity finishes. */
        FINISH,
        /** Its task moves to the back. */
        TASK_TO_BACK
    }

    private static final class Entry<A> {
        final A activity;
        final String component;
        final String affinity;
        boolean finishing;

        Entry(A activity, String component, String affinity) {
            this.activity = activity;
            this.component = component;
            this.affinity = affinity;
        }
    }

    private static final class Task<A> {
        final int id;
        final String packageName;
        final int pid;
        /** The component the task was started with. */
        final String base;
        /** Started by the user with the launcher's intent. */
        final boolean fromLauncher;
        /** Bottom to top. */
        final List<Entry<A>> stack = new ArrayList<>();

        Task(int id, String packageName, int pid, String base, boolean fromLauncher) {
            this.id = id;
            this.packageName = packageName;
            this.pid = pid;
            this.base = base;
            this.fromLauncher = fromLauncher;
        }

        Entry<A> entry(A a) {
            for (Entry<A> e : stack) {
                if (e.activity == a) {
                    return e;
                }
            }
            return null;
        }

        Entry<A> top() {
            for (int i = stack.size() - 1; i >= 0; i--) {
                if (!stack.get(i).finishing) {
                    return stack.get(i);
                }
            }
            return null;
        }

        Entry<A> root() {
            for (Entry<A> e : stack) {
                if (!e.finishing) {
                    return e;
                }
            }
            return null;
        }
    }

    private final List<Task<A>> mTasks = new ArrayList<>();
    private int mNextId = 1;

    /**
     * Puts {@code a} on top of the task of {@code packageName}'s process
     * {@code pid}, a new one when it has no activity left that is not
     * finishing. {@code fromLauncher} says whether the user started it with
     * the launcher's intent; it counts for the first activity of a task.
     * Returns the activity that was on top (to be paused), or null.
     */
    A push(String packageName, int pid, A a, String component, String affinity,
            boolean fromLauncher) {
        Task<A> t = current(packageName, pid);
        if (t == null) {
            t = new Task<>(mNextId++, packageName, pid, component, fromLauncher);
            mTasks.add(t);
        }
        Entry<A> top = t.top();
        t.stack.add(new Entry<>(a, component, affinity));
        return top != null ? top.activity : null;
    }

    /**
     * {@code a} finishes. Returns the activity that is on top now when
     * {@code a} was, and null when it was below another one, when nothing
     * is left, or when it was finishing already.
     */
    A finish(A a) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return null;
        }
        Entry<A> e = t.entry(a);
        boolean wasTop = t.top() == e;
        e.finishing = true;
        Entry<A> top = wasTop ? t.top() : null;
        return top != null ? top.activity : null;
    }

    /** Finishes the whole task of {@code a}: those that were not finishing, top first. */
    List<A> finishTask(A a) {
        List<A> out = new ArrayList<>();
        Task<A> t = taskOf(a);
        for (int i = t != null ? t.stack.size() - 1 : -1; i >= 0; i--) {
            Entry<A> e = t.stack.get(i);
            if (!e.finishing) {
                e.finishing = true;
                out.add(e.activity);
            }
        }
        return out;
    }

    /**
     * Finishes {@code a} and the ones below it down to the first with
     * another affinity ({@code Activity.finishAffinity}): those that were
     * not finishing, top first.
     */
    List<A> finishAffinity(A a) {
        List<A> out = new ArrayList<>();
        Task<A> t = taskOf(a);
        if (t == null) {
            return out;
        }
        Entry<A> from = t.entry(a);
        for (int i = t.stack.indexOf(from); i >= 0; i--) {
            Entry<A> e = t.stack.get(i);
            if (!Objects.equals(e.affinity, from.affinity)) {
                break;
            }
            if (!e.finishing) {
                e.finishing = true;
                out.add(e.activity);
            }
        }
        return out;
    }

    /** {@code a} is gone (destroyed, or it was never created). */
    void remove(A a) {
        Task<A> t = taskOf(a);
        if (t != null) {
            t.stack.remove(t.entry(a));
            if (t.stack.isEmpty()) {
                mTasks.remove(t);
            }
        }
    }

    /** The process {@code pid} ended, and its activities with it. */
    List<A> processDied(int pid) {
        List<A> out = new ArrayList<>();
        for (Task<A> t : new ArrayList<>(mTasks)) {
            if (t.pid == pid) {
                for (Entry<A> e : t.stack) {
                    out.add(e.activity);
                }
                mTasks.remove(t);
            }
        }
        return out;
    }

    /** What an unhandled Back in {@code a} does, as Android's shouldMoveTaskToBack. */
    Back back(A a) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return Back.FINISH;
        }
        Entry<A> e = t.entry(a);
        // Only the activity the task was started with, alone in it: after a
        // splash screen that finished, the next one finishes too.
        boolean home = t.root() == e && t.top() == e && e.component.equals(t.base)
                && t.fromLauncher;
        return home && BACK_AT_ROOT_MOVES_TO_BACK ? Back.TASK_TO_BACK : Back.FINISH;
    }

    /** The activity the user sees of the process's task, or null. */
    A top(String packageName, int pid) {
        Task<A> t = current(packageName, pid);
        return t != null ? t.top().activity : null;
    }

    /** Whether {@code a} is the topmost activity of its task that is not finishing. */
    boolean isTop(A a) {
        Task<A> t = taskOf(a);
        return t != null && t.top() != null && t.top().activity == a;
    }

    /** Whether {@code a} is the lowest activity of its task that is not finishing. */
    boolean isRoot(A a) {
        Task<A> t = taskOf(a);
        return t != null && t.root() != null && t.root().activity == a;
    }

    /** The id of {@code a}'s task, from 1, or {@link #INVALID_TASK}. */
    int idOf(A a) {
        Task<A> t = taskOf(a);
        return t != null ? t.id : INVALID_TASK;
    }

    /** All activities of the process, bottom to top, the finishing ones included. */
    List<A> stack(String packageName, int pid) {
        List<A> out = new ArrayList<>();
        for (Task<A> t : mTasks) {
            if (t.pid == pid && t.packageName.equals(packageName)) {
                for (Entry<A> e : t.stack) {
                    out.add(e.activity);
                }
            }
        }
        return out;
    }

    /** Whether the process has an activity that is not finishing. */
    boolean running(String packageName, int pid) {
        return current(packageName, pid) != null;
    }

    /** Whether the process still has a finishing activity that is not destroyed. */
    boolean finishing(String packageName, int pid) {
        for (Task<A> t : mTasks) {
            if (t.pid == pid && t.packageName.equals(packageName)) {
                for (Entry<A> e : t.stack) {
                    if (e.finishing) {
                        return true;
                    }
                }
            }
        }
        return false;
    }

    private Task<A> current(String packageName, int pid) {
        for (Task<A> t : mTasks) {
            if (t.pid == pid && t.packageName.equals(packageName) && t.top() != null) {
                return t;
            }
        }
        return null;
    }

    private Task<A> taskOf(A a) {
        for (Task<A> t : mTasks) {
            if (t.entry(a) != null) {
                return t;
            }
        }
        return null;
    }
}
