package org.andruna.server;

import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.Objects;
import java.util.function.Supplier;

/**
 * Where a start of an activity goes: the one path of every start (apps,
 * pending intents, notification clicks, the Start menu), with Android's
 * launch modes and flags (docs/plan/activity-process-model.md, stage 3).
 * {@link #start} picks the task, changes {@link Tasks}, and says what is
 * left to do: which activities finish, which existing one gets the intent
 * ({@code onNewIntent}), and which new one was put on top.
 *
 * <p>The order of the decisions is that of Android's ActivityStarter: the
 * flags that the target's launch mode and the caller add, the task, what
 * the flags do to that task, and last whether the top activity takes the
 * intent itself.
 *
 * <p>A package has one window for all its tasks (ADR 0088), so a task that
 * Android would show in another window comes to the front of that one.
 * {@code allowTaskReparenting} is not followed.
 *
 * <p>Not thread-safe: {@link ActivityTaskManagerService} calls it under its
 * lock. Plain Java, so the host tests run it.
 *
 * @param <A> the activity
 */
final class ActivityStarts<A> {
    // ActivityInfo.launchMode.
    static final int STANDARD = 0;
    static final int SINGLE_TOP = 1;
    static final int SINGLE_TASK = 2;
    static final int SINGLE_INSTANCE = 3;
    static final int SINGLE_INSTANCE_PER_TASK = 4;

    // ActivityInfo.documentLaunchMode.
    static final int DOCUMENT_NONE = 0;
    static final int DOCUMENT_INTO_EXISTING = 1;
    static final int DOCUMENT_ALWAYS = 2;
    static final int DOCUMENT_NEVER = 3;

    // Intent.FLAG_ACTIVITY_*.
    static final int FLAG_SINGLE_TOP = 0x20000000;
    static final int FLAG_NEW_TASK = 0x10000000;
    static final int FLAG_MULTIPLE_TASK = 0x08000000;
    static final int FLAG_CLEAR_TOP = 0x04000000;
    static final int FLAG_RESET_TASK_IF_NEEDED = 0x00200000;
    static final int FLAG_NEW_DOCUMENT = 0x00080000;
    static final int FLAG_REORDER_TO_FRONT = 0x00020000;
    static final int FLAG_CLEAR_TASK = 0x00008000;

    /** Who asks for a start. */
    enum Origin {
        /** An app's own call. */
        APP,
        /** A pending intent that an app or a service of the system sent. */
        PENDING_INTENT,
        /** The user: the Start menu, a notification, a link from outside. */
        USER
    }

    /**
     * Whether a start is allowed at all: the user may always start, others
     * only from something the user sees. {@code caller}: the app that calls
     * or sent the pending intent is visible, or was a moment ago;
     * {@code creator}: the app that made the pending intent is.
     * {@code ownTask}: the target is the app's own and it has activities in
     * a window; the new one waits there, and its window stays where it is.
     */
    static boolean allowed(Origin origin, boolean caller, boolean creator, boolean ownTask) {
        return origin == Origin.USER || caller || ownTask
                || (origin == Origin.PENDING_INTENT && creator);
    }

    // Intent.ACTION_MAIN, Intent.CATEGORY_HOME and Intent.CATEGORY_DEFAULT.
    static final String ACTION_MAIN = "android.intent.action.MAIN";
    static final String CATEGORY_HOME = "android.intent.category.HOME";
    static final String CATEGORY_DEFAULT = "android.intent.category.DEFAULT";

    /**
     * Whether a start asks for the device's home screen (ADR 0233):
     * {@code ACTION_MAIN} in {@code CATEGORY_HOME}, with no category but
     * {@code CATEGORY_DEFAULT} besides, as a launcher's filter takes it.
     * {@code other}: the intent has what no launcher takes (data, a type)
     * or names an app (a component, the package of an installed app, a
     * selector); such a start is resolved as any other.
     */
    static boolean home(String action, Collection<String> categories, boolean other) {
        if (other || !ACTION_MAIN.equals(action) || categories == null
                || !categories.contains(CATEGORY_HOME)) {
            return false;
        }
        for (String c : categories) {
            if (!CATEGORY_HOME.equals(c) && !CATEGORY_DEFAULT.equals(c)) {
                return false;
            }
        }
        return true;
    }

    /** One start. */
    static final class Request<A> {
        final Tasks.Spec target;
        /** The intent's flags. */
        final int flags;
        /** {@code ActivityInfo.documentLaunchMode}. */
        final int documentMode;
        /** The intent's data, for documents; null without. */
        final Object data;
        /** The activity that starts it, or null (a service, a pending intent, the user). */
        final A source;
        /** The activity that gets a result, or null. */
        final A resultTo;
        /** The target's running process, or {@link Tasks#NO_PROCESS}. */
        final int pid;

        Request(Tasks.Spec target, int flags, int documentMode, Object data, A source, A resultTo,
                int pid) {
            this.target = target;
            this.flags = flags;
            this.documentMode = documentMode;
            this.data = data;
            this.source = source;
            this.resultTo = resultTo;
            this.pid = pid;
        }
    }

    /** As {@code ActivityManager}'s codes from START_SUCCESS on. */
    enum Result {
        /** A new activity was put on its task. */
        STARTED,
        /** Nothing new: the task came to the front. */
        TASK_TO_FRONT,
        /** Nothing new in the front task. */
        DELIVERED_TO_TOP
    }

    /** What a start did to the tasks. */
    static final class Outcome<A> {
        Result result;
        /** The new activity, or the one that is on top of the task now. */
        A activity;
        /** {@link #activity} existed and gets the intent. */
        boolean newIntent;
        /** The result asked for is canceled at once: the start went to another task. */
        boolean resultCanceled;
        /** The activities that finish for it, top first. */
        final List<A> finished = new ArrayList<>();
    }

    private final Tasks<A> mTasks;

    ActivityStarts(Tasks<A> tasks) {
        mTasks = tasks;
    }

    private static boolean has(int flags, int flag) {
        return (flags & flag) != 0;
    }

    /** The intent's flags with what the manifest's document mode says. */
    private static int withDocumentMode(int flags, int launchMode, int documentMode) {
        if (launchMode == SINGLE_INSTANCE || launchMode == SINGLE_TASK) {
            // Their one instance rules out a task per document.
            return has(flags, FLAG_NEW_DOCUMENT)
                    ? flags & ~(FLAG_NEW_DOCUMENT | FLAG_MULTIPLE_TASK) : flags;
        }
        switch (documentMode) {
            case DOCUMENT_INTO_EXISTING:
                return flags | FLAG_NEW_DOCUMENT;
            case DOCUMENT_ALWAYS:
                return flags | FLAG_NEW_DOCUMENT | FLAG_MULTIPLE_TASK;
            case DOCUMENT_NEVER:
                return flags & ~FLAG_MULTIPLE_TASK;
            default:
                return flags;
        }
    }

    /**
     * Does the start {@code r}; {@code create} makes the new activity when
     * one is needed.
     */
    Outcome<A> start(Request<A> r, Supplier<A> create) {
        Outcome<A> out = new Outcome<>();
        Tasks.Spec target = r.target;
        int mode = target.launchMode;
        int flags = withDocumentMode(r.flags, mode, r.documentMode);
        A resultTo = r.resultTo;
        if (resultTo != null && has(flags, FLAG_NEW_TASK)) {
            // Android gives no result across tasks.
            out.resultCanceled = true;
            resultTo = null;
        }
        if (has(flags, FLAG_NEW_DOCUMENT) && resultTo == null) {
            flags |= FLAG_NEW_TASK;
        }
        boolean oneInstance = mode == SINGLE_TASK || mode == SINGLE_INSTANCE
                || mode == SINGLE_INSTANCE_PER_TASK;
        if (r.source == null || mTasks.isFinishing(r.source) || oneInstance
                || mTasks.specOf(r.source).launchMode == SINGLE_INSTANCE) {
            flags |= FLAG_NEW_TASK;
        }
        boolean document = has(flags, FLAG_NEW_DOCUMENT);

        // Which task.
        Object shown = document ? (r.data != null ? r.data : "") : null;
        Tasks.Task<A> task = null;
        boolean reused = false;
        if (resultTo == null && has(flags, FLAG_NEW_TASK)
                && (!has(flags, FLAG_MULTIPLE_TASK) || mode == SINGLE_TASK
                        || mode == SINGLE_INSTANCE)) {
            task = mode == SINGLE_INSTANCE ? mTasks.holding(target.component)
                    : mTasks.find(target, shown);
            if (task != null && mode == SINGLE_INSTANCE_PER_TASK
                    && !task.base().component.equals(target.component)) {
                task = null;
            }
            reused = task != null;
        }
        if (task == null && r.source != null
                && (resultTo != null || !has(flags, FLAG_NEW_TASK))) {
            task = mTasks.taskOf(r.source);
        }
        if (task == null) {
            return add(out, mTasks.create(target, shown), r, create);
        }

        // What the flags do to it.
        boolean moved = mTasks.toFront(task);
        boolean singleTop = has(flags, FLAG_SINGLE_TOP) || mode == SINGLE_TOP;
        boolean intoDocument = document && !has(flags, FLAG_MULTIPLE_TASK);
        boolean adding;
        A takes = null;
        if (has(flags, FLAG_NEW_TASK) && has(flags, FLAG_CLEAR_TASK)) {
            out.finished.addAll(mTasks.finishAll(task));
            task.rebase(target);
            adding = true;
        } else if (has(flags, FLAG_CLEAR_TOP) || intoDocument || oneInstance) {
            takes = task.topmost(target.component);
            adding = takes == null;
            if (takes != null) {
                out.finished.addAll(mTasks.finishAbove(takes));
                if (mode == STANDARD && !singleTop && !intoDocument) {
                    // It does not expect onNewIntent: a new instance takes its place.
                    if (mTasks.isRoot(takes)) {
                        task.rebase(target);
                    }
                    mTasks.finish(takes);
                    out.finished.add(takes);
                    takes = null;
                    adding = true;
                }
            }
        } else if (has(flags, FLAG_REORDER_TO_FRONT)) {
            takes = task.topmost(target.component);
            adding = takes == null;
            if (takes != null) {
                mTasks.toTop(takes);
            }
        } else if (task.base().component.equals(target.component)) {
            if (singleTop && task.topIs(target.component) && resultTo == null) {
                takes = task.top();
                adding = false;
            } else {
                // The same start again (the launcher's) only shows the task.
                adding = !reused || !Objects.equals(task.base().filter, target.filter);
            }
        } else {
            adding = !reused || !has(flags, FLAG_RESET_TASK_IF_NEEDED);
        }

        if (adding && resultTo == null && (singleTop || mode == SINGLE_TASK)
                && task.topIs(target.component)) {
            takes = task.top();
            adding = false;
        }
        if (adding) {
            return add(out, task, r, create);
        }
        if (takes != null && mTasks.isRoot(takes)) {
            task.rebase(target);
        }
        out.activity = takes != null ? takes : task.top();
        out.newIntent = takes != null;
        out.result = moved ? Result.TASK_TO_FRONT : Result.DELIVERED_TO_TOP;
        return out;
    }

    private Outcome<A> add(Outcome<A> out, Tasks.Task<A> task, Request<A> r, Supplier<A> create) {
        out.activity = create.get();
        out.result = Result.STARTED;
        mTasks.add(task, out.activity, r.target, r.pid);
        return out;
    }
}
