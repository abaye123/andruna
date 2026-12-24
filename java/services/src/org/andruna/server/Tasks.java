package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.Objects;
import java.util.function.IntPredicate;

/**
 * The tasks and their back stacks: which activity is above which, what
 * shows again when one finishes, and what Back does at the root
 * (docs/plan/activity-process-model.md, stages 1 and 3).
 *
 * <p>The tasks are ordered, the front one last. A task holds activities of
 * one package, and of others that were started into it (for a result, or
 * without {@code FLAG_ACTIVITY_NEW_TASK}). Each activity shows in a window of
 * its own process ({@link AppWindows} says which one): a window shows its
 * activities, those of the front task on top ({@link #stack}). Which task an
 * activity goes to is {@link ActivityStarts}' decision.
 *
 * <p>An activity counts as finishing from {@link #finish} on, and stays
 * known until {@link #remove}. One whose process is not attached yet has
 * the process {@link #NO_PROCESS}.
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

    /** The process of an activity that waits for its process to start. */
    static final int NO_PROCESS = 0;

    /** For the questions about a window: every window of the process. */
    static final int ANY_WINDOW = -1;

    /** What an unhandled Back does. */
    enum Back {
        /** The activity finishes. */
        FINISH,
        /** Its task moves to the back. */
        TASK_TO_BACK
    }

    /** What the tasks know of an activity, from its manifest entry and its intent. */
    static final class Spec {
        final String packageName;
        /** Package and class; an alias counts as its target. */
        final String component;
        /** Compared within the package only (affinities do not cross uids); null for none. */
        final String affinity;
        /** {@code ActivityInfo.launchMode}. */
        final int launchMode;
        /** Equal for intents that {@code Intent.filterEquals} calls equal. */
        final Object filter;
        /** Started by the user with the launcher's intent. */
        final boolean fromLauncher;

        Spec(String packageName, String component, String affinity, int launchMode,
                Object filter, boolean fromLauncher) {
            this.packageName = packageName;
            this.component = component;
            this.affinity = affinity;
            this.launchMode = launchMode;
            this.filter = filter;
            this.fromLauncher = fromLauncher;
        }

        private boolean sameAffinity(Spec o) {
            return packageName.equals(o.packageName) && Objects.equals(affinity, o.affinity);
        }
    }

    private static final class Entry<A> {
        final A activity;
        final Spec spec;
        int pid;
        /** The window of the process it shows in, or {@link AppWindows#NONE}. */
        int window;
        boolean finishing;

        Entry(A activity, Spec spec, int pid) {
            this.activity = activity;
            this.spec = spec;
            this.pid = pid;
            this.window = pid != NO_PROCESS ? AppWindows.FIRST : AppWindows.NONE;
        }

        /** Whether it is in {@code w}, or for {@link #ANY_WINDOW} in any one, of {@code p}. */
        boolean in(int p, int w) {
            return pid == p && (w == ANY_WINDOW || window == w);
        }
    }

    /** One task; {@link ActivityStarts} picks and fills them. */
    static final class Task<A> {
        final int id;
        /** What the task was started with. */
        private Spec mBase;
        /** The document it shows ({@code FLAG_ACTIVITY_NEW_DOCUMENT}), or null. */
        private final Object mDocument;
        /** What its activity set last (ActivityManager.TaskDescription), or null. */
        Object description;
        /** Bottom to top. */
        private final List<Entry<A>> mStack = new ArrayList<>();

        private Task(int id, Spec base, Object document) {
            this.id = id;
            mBase = base;
            mDocument = document;
        }

        Spec base() {
            return mBase;
        }

        /** The task is the one of {@code spec} from now on (its root got another intent). */
        void rebase(Spec spec) {
            mBase = spec;
        }

        private Entry<A> entry(A a) {
            for (Entry<A> e : mStack) {
                if (e.activity == a) {
                    return e;
                }
            }
            return null;
        }

        private Entry<A> topEntry() {
            for (int i = mStack.size() - 1; i >= 0; i--) {
                if (!mStack.get(i).finishing) {
                    return mStack.get(i);
                }
            }
            return null;
        }

        private Entry<A> rootEntry() {
            for (Entry<A> e : mStack) {
                if (!e.finishing) {
                    return e;
                }
            }
            return null;
        }

        /** The lowest activity that does not finish, or null. */
        A root() {
            Entry<A> e = rootEntry();
            return e != null ? e.activity : null;
        }

        /** The number of activities that do not finish. */
        int size() {
            int n = 0;
            for (Entry<A> e : mStack) {
                n += e.finishing ? 0 : 1;
            }
            return n;
        }

        /** The topmost activity that does not finish, or null. */
        A top() {
            Entry<A> e = topEntry();
            return e != null ? e.activity : null;
        }

        /** Whether the top one is an instance of {@code component}. */
        boolean topIs(String component) {
            Entry<A> e = topEntry();
            return e != null && e.spec.component.equals(component);
        }

        /** The topmost instance of {@code component} that does not finish, or null. */
        A topmost(String component) {
            for (int i = mStack.size() - 1; i >= 0; i--) {
                Entry<A> e = mStack.get(i);
                if (!e.finishing && e.spec.component.equals(component)) {
                    return e.activity;
                }
            }
            return null;
        }

        private List<A> finishFrom(int lowest) {
            List<A> out = new ArrayList<>();
            for (int i = mStack.size() - 1; i >= lowest; i--) {
                Entry<A> e = mStack.get(i);
                if (!e.finishing) {
                    e.finishing = true;
                    out.add(e.activity);
                }
            }
            return out;
        }
    }

    /** Back to front. */
    private final List<Task<A>> mTasks = new ArrayList<>();
    private int mNextId = 1;

    // --- where starts put activities ---------------------------------------------

    /** A new task in front, for {@code base}; {@code document}: what it shows, or null. */
    Task<A> create(Spec base, Object document) {
        Task<A> t = new Task<>(mNextId++, base, document);
        mTasks.add(t);
        return t;
    }

    /** Puts {@code a} on top of {@code t}. */
    void add(Task<A> t, A a, Spec spec, int pid) {
        t.mStack.add(new Entry<>(a, spec, pid));
    }

    /** {@code a}'s process {@code pid} attached. */
    void attached(A a, int pid) {
        Task<A> t = taskOf(a);
        if (t != null) {
            Entry<A> e = t.entry(a);
            e.pid = pid;
            if (e.window == AppWindows.NONE) {
                e.window = AppWindows.FIRST;
            }
        }
    }

    /** {@code a} shows in the window {@code window} of its process from now on. */
    void moveToWindow(A a, int window) {
        Task<A> t = taskOf(a);
        if (t != null) {
            t.entry(a).window = window;
        }
    }

    /**
     * The window of the other activities {@code a}'s task has in the process
     * {@code pid}, the topmost one's that {@code usable} takes, or
     * {@link AppWindows#NONE}.
     */
    int windowOfTask(A a, int pid, IntPredicate usable) {
        Task<A> t = taskOf(a);
        for (int i = t != null ? t.mStack.size() - 1 : -1; i >= 0; i--) {
            Entry<A> e = t.mStack.get(i);
            if (e.activity != a && e.pid == pid && usable.test(e.window)) {
                return e.window;
            }
        }
        return AppWindows.NONE;
    }

    /** The window of the process {@code pid} in which the user was last, or NONE. */
    int frontWindow(int pid) {
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            List<Entry<A>> all = mTasks.get(i).mStack;
            for (int j = all.size() - 1; j >= 0; j--) {
                if (all.get(j).pid == pid && !all.get(j).finishing
                        && all.get(j).window != AppWindows.NONE) {
                    return all.get(j).window;
                }
            }
        }
        return AppWindows.NONE;
    }

    /** Every activity, those of the front task first, each task's from its root. */
    List<A> frontFirst() {
        List<A> out = new ArrayList<>();
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            for (Entry<A> e : mTasks.get(i).mStack) {
                out.add(e.activity);
            }
        }
        return out;
    }

    /** Brings {@code t} to the front; false when it was there already. */
    boolean toFront(Task<A> t) {
        if (mTasks.get(mTasks.size() - 1) == t) {
            return false;
        }
        mTasks.remove(t);
        mTasks.add(t);
        return true;
    }

    /** Brings {@code a} to the top of its task. */
    void toTop(A a) {
        Task<A> t = taskOf(a);
        Entry<A> e = t.entry(a);
        t.mStack.remove(e);
        t.mStack.add(e);
    }

    /**
     * The task a start of {@code spec} into an existing task goes to: one
     * that was started with the same activity, else one of its affinity;
     * the front one of several. A task of a document only for the same
     * document, and one of a {@code singleInstance} activity never.
     */
    Task<A> find(Spec spec, Object document) {
        Task<A> sameAffinity = null;
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            Task<A> t = mTasks.get(i);
            Entry<A> top = t.topEntry();
            if (top == null || top.spec.launchMode == ActivityStarts.SINGLE_INSTANCE
                    || !Objects.equals(t.mDocument, document)) {
                continue;
            }
            if (t.mBase.component.equals(spec.component)) {
                return t;
            }
            if (sameAffinity == null && document == null && spec.affinity != null
                    && t.mBase.sameAffinity(spec)) {
                sameAffinity = t;
            }
        }
        return sameAffinity;
    }

    /** The front task with an instance of {@code component}, or null. */
    Task<A> holding(String component) {
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            if (mTasks.get(i).topmost(component) != null) {
                return mTasks.get(i);
            }
        }
        return null;
    }

    /**
     * The tasks that apps of {@code packages} started, the front one first;
     * those whose activities all finish are gone.
     */
    List<Task<A>> ofPackages(Collection<String> packages) {
        List<Task<A>> out = new ArrayList<>();
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            Task<A> t = mTasks.get(i);
            if (t.top() != null && packages.contains(t.mBase.packageName)) {
                out.add(t);
            }
        }
        return out;
    }

    /**
     * The activity of {@code packageName} the user saw last: the topmost one
     * in the front task that has one, or null.
     */
    A front(String packageName) {
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            List<Entry<A>> all = mTasks.get(i).mStack;
            for (int j = all.size() - 1; j >= 0; j--) {
                Entry<A> e = all.get(j);
                if (!e.finishing && e.spec.packageName.equals(packageName)) {
                    return e.activity;
                }
            }
        }
        return null;
    }

    /** {@code a}'s task, or null. */
    Task<A> taskOf(A a) {
        for (Task<A> t : mTasks) {
            if (t.entry(a) != null) {
                return t;
            }
        }
        return null;
    }

    /** The activities of {@code a}'s task, the finishing ones included. */
    List<A> members(A a) {
        List<A> out = new ArrayList<>();
        Task<A> t = taskOf(a);
        if (t != null) {
            for (Entry<A> e : t.mStack) {
                out.add(e.activity);
            }
        }
        return out;
    }

    /** What is known of {@code a}, or null without a task. */
    Spec specOf(A a) {
        Task<A> t = taskOf(a);
        return t != null ? t.entry(a).spec : null;
    }

    /** Whether {@code a} finishes, or has no task any more. */
    boolean isFinishing(A a) {
        Task<A> t = taskOf(a);
        return t == null || t.entry(a).finishing;
    }

    // --- finishing ---------------------------------------------------------------

    /**
     * {@code a} finishes. Returns the activity that is on top of its task
     * now when {@code a} was, and null when it was below another one, when
     * nothing is left, or when it was finishing already.
     */
    A finish(A a) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return null;
        }
        Entry<A> e = t.entry(a);
        boolean wasTop = t.topEntry() == e;
        e.finishing = true;
        return wasTop ? t.top() : null;
    }

    /** Finishes those above {@code a} in its task, top first. */
    List<A> finishAbove(A a) {
        Task<A> t = taskOf(a);
        return t.finishFrom(t.mStack.indexOf(t.entry(a)) + 1);
    }

    /** Finishes the whole task of {@code a}: those that were not finishing, top first. */
    List<A> finishTask(A a) {
        Task<A> t = taskOf(a);
        return t != null ? finishAll(t) : new ArrayList<>();
    }

    /** As {@link #finishTask}, for {@code t}, which stays for the next activity. */
    List<A> finishAll(Task<A> t) {
        return t.finishFrom(0);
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
        for (int i = t.mStack.indexOf(from); i >= 0; i--) {
            Entry<A> e = t.mStack.get(i);
            if (!e.spec.sameAffinity(from.spec)) {
                break;
            }
            if (!e.finishing) {
                e.finishing = true;
                out.add(e.activity);
            }
        }
        return out;
    }

    /**
     * Finishes {@code a} and the ones below it down to {@code stop}, which
     * stays, or down to the root without one: those that were not
     * finishing, top first. Up does this ({@code Task.navigateUpTo}).
     */
    List<A> finishDownTo(A a, A stop) {
        List<A> out = new ArrayList<>();
        Task<A> t = taskOf(a);
        if (t == null) {
            return out;
        }
        for (int i = t.mStack.indexOf(t.entry(a)); i >= 0; i--) {
            Entry<A> e = t.mStack.get(i);
            if (e.activity == stop) {
                break;
            }
            if (!e.finishing) {
                e.finishing = true;
                out.add(e.activity);
            }
        }
        return out;
    }

    /** The activities below {@code a} in its task that do not finish, the nearest first. */
    List<A> below(A a) {
        List<A> out = new ArrayList<>();
        Task<A> t = taskOf(a);
        if (t == null) {
            return out;
        }
        for (int i = t.mStack.indexOf(t.entry(a)) - 1; i >= 0; i--) {
            Entry<A> e = t.mStack.get(i);
            if (!e.finishing) {
                out.add(e.activity);
            }
        }
        return out;
    }

    /**
     * Whether Up from {@code a} to an activity of the affinity
     * {@code destAffinity} needs a new task ({@code Activity.shouldUpRecreateTask},
     * as {@code Task.shouldUpRecreateTaskLocked} decides): the task has
     * another affinity, or none; or {@code a} is the root of a document's
     * task and the task behind it has another affinity, or there is none.
     */
    boolean shouldUpRecreate(A a, String destAffinity) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return false;
        }
        Entry<A> e = t.entry(a);
        if (!sameAffinity(t, e.spec.packageName, destAffinity)) {
            return true;
        }
        if (t.rootEntry() == e && t.mDocument != null) {
            Task<A> behind = null;
            for (int i = mTasks.indexOf(t) - 1; i >= 0 && behind == null; i--) {
                if (mTasks.get(i).top() != null) {
                    behind = mTasks.get(i);
                }
            }
            return behind == null || !sameAffinity(behind, e.spec.packageName, destAffinity);
        }
        return false;
    }

    /** Whether {@code t} has the affinity {@code affinity} of {@code packageName}. */
    private static boolean sameAffinity(Task<?> t, String packageName, String affinity) {
        return t.mBase.affinity != null && t.mBase.packageName.equals(packageName)
                && t.mBase.affinity.equals(affinity);
    }

    /**
     * The window {@code window} of the process {@code pid} closes: its
     * activities finish, and in each task what is above the lowest of them,
     * other packages' activities included. Those that were not finishing, top
     * first.
     */
    List<A> finishWindow(int pid, int window) {
        List<A> out = new ArrayList<>();
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            Task<A> t = mTasks.get(i);
            for (int j = 0; j < t.mStack.size(); j++) {
                Entry<A> e = t.mStack.get(j);
                if (e.in(pid, window) && !e.finishing) {
                    out.addAll(t.finishFrom(j));
                    break;
                }
            }
        }
        return out;
    }

    /** {@code a} is gone (destroyed, or it was never created). */
    void remove(A a) {
        Task<A> t = taskOf(a);
        if (t != null) {
            t.mStack.remove(t.entry(a));
            if (t.mStack.isEmpty()) {
                mTasks.remove(t);
            }
        }
    }

    /**
     * The process {@code pid} ended, and its activities with it; other
     * processes' activities in the same tasks stay.
     */
    List<A> processDied(int pid) {
        return processDied(pid, a -> false);
    }

    /**
     * As above, but the activities {@code again} takes stay and wait for a
     * new process, as long as nothing in front of them is gone with this one
     * (but for what finishes), in any task, and no other process's activity
     * covers them in theirs: nothing the user did not ask for comes up. It
     * is asked from the front on, until the first one that does not stay.
     */
    List<A> processDied(int pid, java.util.function.Predicate<A> again) {
        // Found from the front on; the answer is the other way round.
        java.util.LinkedList<A> out = new java.util.LinkedList<>();
        boolean stay = true;
        for (int i = mTasks.size() - 1; i >= 0; i--) {
            Task<A> t = mTasks.get(i);
            boolean covered = false;
            for (int j = t.mStack.size() - 1; j >= 0; j--) {
                Entry<A> e = t.mStack.get(j);
                if (e.pid != pid) {
                    covered |= !e.finishing;
                    continue;
                }
                if (!e.finishing) {
                    stay = stay && !covered && again.test(e.activity);
                    if (stay) {
                        e.pid = NO_PROCESS;
                        e.window = AppWindows.NONE;
                        continue;
                    }
                }
                out.addFirst(e.activity);
                t.mStack.remove(j);
            }
            if (t.mStack.isEmpty()) {
                mTasks.remove(i);
            }
        }
        return out;
    }

    // --- one activity ------------------------------------------------------------

    /** What an unhandled Back in {@code a} does, as Android's shouldMoveTaskToBack. */
    Back back(A a) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return Back.FINISH;
        }
        Entry<A> e = t.entry(a);
        // Only the activity the task was started with, alone in it: after a
        // splash screen that finished, the next one finishes too.
        boolean home = t.rootEntry() == e && t.topEntry() == e
                && e.spec.component.equals(t.mBase.component) && t.mBase.fromLauncher;
        return home && BACK_AT_ROOT_MOVES_TO_BACK ? Back.TASK_TO_BACK : Back.FINISH;
    }

    /** Whether {@code a} is the topmost activity of its task that is not finishing. */
    boolean isTop(A a) {
        Task<A> t = taskOf(a);
        return t != null && t.top() == a;
    }

    /** Whether {@code a} is the lowest activity of its task that is not finishing. */
    boolean isRoot(A a) {
        Task<A> t = taskOf(a);
        return t != null && t.rootEntry() != null && t.rootEntry().activity == a;
    }

    /**
     * Whether an activity of another window is above {@code a} in its task,
     * another package's, or in another window of its own (ADR 0262):
     * {@code a} stays paused, though its window may show beside that one's.
     */
    boolean underAnotherWindow(A a) {
        Task<A> t = taskOf(a);
        if (t == null) {
            return false;
        }
        Entry<A> mine = t.entry(a);
        for (int i = t.mStack.indexOf(mine) + 1; i < t.mStack.size(); i++) {
            Entry<A> e = t.mStack.get(i);
            if (!e.finishing && (!e.in(mine.pid, mine.window)
                    || !e.spec.packageName.equals(mine.spec.packageName))) {
                return true;
            }
        }
        return false;
    }

    /**
     * One activity of each window that shows {@code a}'s task, {@code a}
     * for its own: a task has one in each process it is in (ADR 0262, ADR
     * 0270), and one where another task is on top does not show this one.
     */
    List<A> shownBy(A a) {
        List<A> out = new ArrayList<>();
        out.add(a);
        Task<A> t = taskOf(a);
        if (t == null) {
            return out;
        }
        Entry<A> own = t.entry(a);
        for (Entry<A> e : t.mStack) {
            if (!e.in(own.pid, own.window) && e.pid != NO_PROCESS
                    && top(e.spec.packageName, e.pid, e.window) == e.activity) {
                out.add(e.activity);
            }
        }
        return out;
    }

    /** The id of {@code a}'s task, from 1, or {@link #INVALID_TASK}. */
    int idOf(A a) {
        Task<A> t = taskOf(a);
        return t != null ? t.id : INVALID_TASK;
    }

    // --- one window --------------------------------------------------------------

    /**
     * The activities in the window {@code window} of the process, bottom to
     * top, the finishing ones included.
     */
    List<A> stack(String packageName, int pid, int window) {
        List<A> out = new ArrayList<>();
        for (Task<A> t : mTasks) {
            for (Entry<A> e : t.mStack) {
                if (e.in(pid, window) && e.spec.packageName.equals(packageName)) {
                    out.add(e.activity);
                }
            }
        }
        return out;
    }

    /** The activity on top in the window that is not finishing, or null. */
    A top(String packageName, int pid, int window) {
        A top = null;
        for (Task<A> t : mTasks) {
            for (Entry<A> e : t.mStack) {
                if (e.in(pid, window) && !e.finishing
                        && e.spec.packageName.equals(packageName)) {
                    top = e.activity;
                }
            }
        }
        return top;
    }

    /** Whether the window has an activity that is not finishing. */
    boolean running(String packageName, int pid, int window) {
        return top(packageName, pid, window) != null;
    }

    /** Whether the window still has a finishing activity that is not destroyed. */
    boolean finishing(String packageName, int pid, int window) {
        for (Task<A> t : mTasks) {
            for (Entry<A> e : t.mStack) {
                if (e.in(pid, window) && e.finishing
                        && e.spec.packageName.equals(packageName)) {
                    return true;
                }
            }
        }
        return false;
    }
}
