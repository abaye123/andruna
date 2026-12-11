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

    // ActivityInfo.launchMode and Intent flags, by their values: plain Java.
    private static final int LAUNCH_SINGLE_TASK = 2;
    private static final int LAUNCH_SINGLE_INSTANCE = 3;
    private static final int FLAG_SINGLE_TOP = 0x20000000;
    private static final int FLAG_CLEAR_TOP = 0x04000000;

    /** What a start does with the activities that are there. */
    static final class Reuse<A> {
        /** The one that gets the intent (onNewIntent), or null: a new one is created. */
        final A activity;
        /** Those that finish, top first; they count as finishing already. */
        final List<A> cleared;

        Reuse(A activity, List<A> cleared) {
            this.activity = activity;
            this.cleared = cleared;
        }
    }

    /**
     * Whether a start of {@code component} with its manifest's
     * {@code launchMode} and the intent's {@code flags} reuses an activity
     * of the process's task, as Android does within one task:
     *
     * <ul>
     * <li>singleTop (or FLAG_ACTIVITY_SINGLE_TOP): the one on top;
     * <li>singleTask, or FLAG_ACTIVITY_CLEAR_TOP: the highest one, and those
     *     above it finish. One of standard mode finishes too and is created
     *     again, without FLAG_ACTIVITY_SINGLE_TOP;
     * <li>singleInstance: the one there is. It has a task of its own on
     *     Android, so the others stay; here it moves to the top.
     * </ul>
     */
    Reuse<A> reuse(String packageName, int pid, String component, int launchMode, int flags) {
        Task<A> t = current(packageName, pid);
        Entry<A> found = null;
        for (int i = t != null ? t.stack.size() - 1 : -1; i >= 0; i--) {
            Entry<A> e = t.stack.get(i);
            if (!e.finishing && e.component.equals(component)) {
                found = e;
                break;
            }
        }
        if (found == null) {
            return new Reuse<>(null, List.of());
        }
        if (launchMode >= LAUNCH_SINGLE_INSTANCE) {
            t.stack.remove(found);
            t.stack.add(found);
            return new Reuse<>(found.activity, List.of());
        }
        boolean singleTop = launchMode != 0 || (flags & FLAG_SINGLE_TOP) != 0;
        if (launchMode != LAUNCH_SINGLE_TASK && (flags & FLAG_CLEAR_TOP) == 0) {
            return new Reuse<>(singleTop && t.top() == found ? found.activity : null, List.of());
        }
        List<A> cleared = new ArrayList<>();
        for (int i = t.stack.size() - 1; i >= 0; i--) {
            Entry<A> e = t.stack.get(i);
            if (e == found && singleTop) {
                break;
            }
            if (!e.finishing) {
                e.finishing = true;
                cleared.add(e.activity);
            }
            if (e == found) {
                break;
            }
        }
        return new Reuse<>(singleTop ? found.activity : null, cleared);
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
