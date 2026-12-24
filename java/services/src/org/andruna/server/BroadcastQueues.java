package org.andruna.server;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.LinkedList;
import java.util.List;
import java.util.ListIterator;
import java.util.Map;

/**
 * One queue of deliveries per receiving process, as Android's
 * BroadcastQueueImpl keeps them (ADR 0187, stage 7):
 *
 * <ul>
 *   <li>A process gets its broadcasts in the order they were sent, one at a
 *       time; processes do not wait for each other.</li>
 *   <li>An ordered broadcast goes to one receiver at a time, in order. A
 *       later receiver's process gets nothing sent after it meanwhile.
 *       Every broadcast enters all its queues in one step, so two ordered
 *       ones never wait for each other.</li>
 *   <li>A receiver that may have its process started (a manifest one) waits
 *       for it at the head of its queue alone. At most
 *       {@link #MAX_STARTS} processes are started at once; the others'
 *       queues wait for that, running processes do not.</li>
 *   <li>A broadcast can take the place of older ones of its group that a
 *       receiver did not get yet ({@link Broadcast#replacePending},
 *       {@link Broadcast#mostRecent}).</li>
 * </ul>
 *
 * <p>Events come from any thread. {@link #run}, called on one thread after
 * each event and at the time it returned last, calls the host, never with
 * the lock held. Plain Java, so the host tests run it.
 *
 * @param <P> a running process
 */
final class BroadcastQueues<P> {
    /** How many processes are started for broadcasts at the same time. */
    static final int MAX_STARTS = 2;
    /** How often a process that ends again before it gets its broadcast is started for it. */
    private static final int MAX_TRIES = 2;
    /** {@link #run}: nothing to do until the next event. */
    static final long NEVER = Long.MAX_VALUE;

    /** How a delivery ended. */
    enum End {
        FINISHED,
        TIMED_OUT,
        /** Its process ended. */
        DIED,
        /** Its process did not start. */
        NOT_STARTED,
        /** A newer broadcast of its group took its place. */
        REPLACED,
        /** An ordered broadcast was aborted before it. */
        ABORTED
    }

    /** One receiver of a broadcast. */
    interface Receiver<P> {
        /** The name of its process, which names its queue. */
        String process();

        /** The process it is registered in; null for one whose process may be started. */
        P owner();

        /** Whether it is the same receiver as {@code other}, of another broadcast. */
        boolean same(Receiver<P> other);
    }

    /** One broadcast and its receivers, in order. */
    abstract static class Broadcast<P> {
        final List<? extends Receiver<P>> receivers;
        /** One receiver at a time, each with the result of the last. */
        final boolean ordered;
        /** Takes the place of an older one in its receivers' queues (FLAG_RECEIVER_REPLACE_PENDING). */
        final boolean replacePending;
        /** Its receivers get no older one any more (DELIVERY_GROUP_POLICY_MOST_RECENT). */
        final boolean mostRecent;
        /** The result so far, as the ordered receivers left it; the host's. */
        Object result;

        private final boolean[] ended;
        private int left;
        /** The first receiver that has not ended. */
        private int turn;

        Broadcast(List<? extends Receiver<P>> receivers, boolean ordered,
                boolean replacePending, boolean mostRecent, Object result) {
            this.receivers = receivers;
            this.ordered = ordered;
            this.replacePending = replacePending;
            this.mostRecent = mostRecent;
            this.result = result;
            this.ended = new boolean[receivers.size()];
            this.left = ended.length;
        }

        /** Whether {@code older} is of the same delivery group and sender. */
        abstract boolean sameGroup(Broadcast<P> older);

        private boolean goesTo(Receiver<P> r) {
            for (Receiver<P> mine : receivers) {
                if (mine.same(r)) {
                    return true;
                }
            }
            return false;
        }

        private boolean goesToAllOf(Broadcast<P> other) {
            for (Receiver<P> r : other.receivers) {
                if (!goesTo(r)) {
                    return false;
                }
            }
            return true;
        }
    }

    /** What the queues ask for; called on the thread of {@link #run}. */
    interface Host<P> {
        /**
         * The running process {@code name}, or null. Called with the queues'
         * lock held: it only looks.
         */
        P running(String name);

        /** Starts the process {@code name} for {@code first}; {@link #started} answers. */
        void start(String name, Receiver<P> first);

        /**
         * Sends the broadcast to one receiver in {@code process}. True when
         * the receiver says when it is done ({@link #finished}); false when
         * nothing is waited for, also when it could not be sent.
         */
        boolean deliver(Broadcast<P> b, int receiver, P process);

        /** A delivery that {@link #deliver} answered true for, or that was never made, ended. */
        void ended(Broadcast<P> b, int receiver, P process, End end);

        /** Every receiver ended: the result goes to the sender. */
        void done(Broadcast<P> b);
    }

    private static final class Delivery<P> {
        final Broadcast<P> broadcast;
        final int receiver;
        /** Where it was sent. */
        P process;
        /** When it is not waited for any longer. */
        long deadline;
        int tries;

        Delivery(Broadcast<P> broadcast, int receiver) {
            this.broadcast = broadcast;
            this.receiver = receiver;
        }

        Receiver<P> target() {
            return broadcast.receivers.get(receiver);
        }
    }

    private static final class Queue<P> {
        final String name;
        final LinkedList<Delivery<P>> pending = new LinkedList<>();
        /** The delivery its process works on. */
        Delivery<P> active;
        boolean starting;

        Queue(String name) {
            this.name = name;
        }
    }

    private final Host<P> mHost;
    private final long mTimeoutMs;
    private final Map<String, Queue<P>> mQueues = new LinkedHashMap<>();
    private int mStarts;
    /** Calls to the host that follow from events. */
    private final ArrayDeque<Runnable> mCalls = new ArrayDeque<>();

    /** {@code timeoutMs}: how long a receiver may take. */
    BroadcastQueues(Host<P> host, long timeoutMs) {
        mHost = host;
        mTimeoutMs = timeoutMs;
    }

    /** Sends {@code b}. */
    synchronized void enqueue(Broadcast<P> b) {
        if (b.receivers.isEmpty()) {
            mCalls.add(() -> mHost.done(b));
            return;
        }
        if (b.mostRecent) {
            skipOlder(b);
        }
        for (int i = 0; i < b.receivers.size(); i++) {
            Queue<P> q = mQueues.computeIfAbsent(b.receivers.get(i).process(), Queue::new);
            if (!b.replacePending || b.ordered || !replace(q, b, i)) {
                q.pending.add(new Delivery<>(b, i));
            }
        }
    }

    /**
     * Puts {@code b} where its receiver {@code i} waits for an older one of
     * its group; false when there is none. Ordered ones keep their place:
     * their order between the queues hangs on it.
     */
    private boolean replace(Queue<P> q, Broadcast<P> b, int i) {
        Receiver<P> r = b.receivers.get(i);
        for (ListIterator<Delivery<P>> it = q.pending.listIterator(q.pending.size());
                it.hasPrevious();) {
            Delivery<P> d = it.previous();
            if (!d.broadcast.ordered && d.broadcast != b && r.same(d.target())
                    && b.sameGroup(d.broadcast)) {
                it.set(new Delivery<>(b, i));
                end(d, End.REPLACED);
                return true;
            }
        }
        return false;
    }

    /** Drops what {@code b} makes out of date: older ones of its group for its receivers. */
    private void skipOlder(Broadcast<P> b) {
        List<Delivery<P>> out = new ArrayList<>();
        for (Queue<P> q : mQueues.values()) {
            for (Iterator<Delivery<P>> it = q.pending.iterator(); it.hasNext();) {
                Delivery<P> d = it.next();
                // An ordered one goes on when a receiver would miss it
                // without getting the new one.
                if (b.sameGroup(d.broadcast) && (d.broadcast.ordered
                        ? b.goesToAllOf(d.broadcast) : b.goesTo(d.target()))) {
                    it.remove();
                    out.add(d);
                }
            }
        }
        for (Delivery<P> d : out) {
            end(d, End.REPLACED);
        }
    }

    /**
     * The receiver {@code process} works on is done; an ordered one with
     * its result. Nothing happens when it works on none (it finished after
     * its time).
     */
    synchronized void finished(P process, Object result, boolean abort) {
        for (Queue<P> q : mQueues.values()) {
            Delivery<P> d = q.active;
            if (d == null || d.process != process) {
                continue;
            }
            Broadcast<P> b = d.broadcast;
            if (b.ordered) {
                b.result = result;
            }
            end(d, End.FINISHED);
            if (b.ordered && abort) {
                for (Queue<P> other : mQueues.values()) {
                    drop(other, x -> x.broadcast == b, End.ABORTED);
                }
            }
            return;
        }
    }

    /**
     * {@link Host#start} is answered: the process runs, or did not start.
     * {@code ok} without a process: what waits now is looked at again.
     */
    synchronized void started(String name, boolean ok) {
        Queue<P> q = mQueues.get(name);
        if (q == null || !q.starting) {
            return;
        }
        q.starting = false;
        mStarts--;
        if (!ok) {
            drop(q, d -> d.target().owner() == null, End.NOT_STARTED);
        }
    }

    /**
     * {@code process}, named {@code name}, ended: its registered receivers
     * are gone; the others wait for a new one.
     */
    synchronized void died(String name, P process) {
        Queue<P> q = mQueues.get(name);
        if (q == null) {
            return;
        }
        if (q.active != null && q.active.process == process) {
            end(q.active, End.DIED);
        }
        drop(q, d -> d.target().owner() == process, End.DIED);
    }

    /**
     * Nothing is left for the processes {@code names} says: their package was
     * cleared or removed.
     */
    synchronized void forget(java.util.function.Predicate<String> names) {
        for (Queue<P> q : new ArrayList<>(mQueues.values())) {
            if (!names.test(q.name)) {
                continue;
            }
            if (q.active != null) {
                end(q.active, End.DIED);
            }
            drop(q, d -> true, End.DIED);
        }
    }

    /** What is for the receivers {@code which} says is over: their package was stopped. */
    synchronized void stopped(java.util.function.Predicate<Receiver<P>> which) {
        for (Queue<P> q : new ArrayList<>(mQueues.values())) {
            if (q.active != null && which.test(q.active.target())) {
                end(q.active, End.DIED);
            }
            drop(q, d -> which.test(d.target()), End.DIED);
        }
    }

    private void drop(Queue<P> q, java.util.function.Predicate<Delivery<P>> which, End end) {
        List<Delivery<P>> out = new ArrayList<>();
        q.pending.removeIf(d -> which.test(d) && out.add(d));
        for (Delivery<P> d : out) {
            end(d, end);
        }
    }

    /** {@code d}, which is in no queue any more or active, ended. Locked. */
    private void end(Delivery<P> d, End end) {
        Queue<P> q = mQueues.get(d.target().process());
        if (q.active == d) {
            q.active = null;
        }
        Broadcast<P> b = d.broadcast;
        mCalls.add(() -> mHost.ended(b, d.receiver, d.process, end));
        b.ended[d.receiver] = true;
        while (b.turn < b.ended.length && b.ended[b.turn]) {
            b.turn++;
        }
        if (--b.left == 0) {
            mCalls.add(() -> mHost.done(b));
        }
    }

    /**
     * Does what can be done at {@code now} and returns when to look again,
     * or {@link #NEVER}.
     */
    long run(long now) {
        for (;;) {
            Runnable call = next(now);
            if (call == null) {
                return deadline();
            }
            call.run();
        }
    }

    private synchronized long deadline() {
        long at = NEVER;
        for (Queue<P> q : mQueues.values()) {
            if (q.active != null) {
                at = Math.min(at, q.active.deadline);
            }
        }
        return at;
    }

    private synchronized Runnable next(long now) {
        for (Queue<P> q : mQueues.values()) {
            if (q.active != null && now >= q.active.deadline) {
                end(q.active, End.TIMED_OUT);
            }
        }
        Runnable call = mCalls.poll();
        if (call != null) {
            return call;
        }
        mQueues.values().removeIf(q -> q.active == null && !q.starting && q.pending.isEmpty());
        for (Queue<P> q : mQueues.values()) {
            Delivery<P> d = q.pending.peek();
            if (q.active != null || q.starting || d == null
                    || (d.broadcast.ordered && d.broadcast.turn != d.receiver)) {
                continue;
            }
            P process = d.target().owner();
            if (process == null) {
                process = mHost.running(q.name);
            }
            if (process != null) {
                q.pending.remove();
                q.active = d;
                d.process = process;
                d.deadline = now + mTimeoutMs;
                return () -> send(d);
            }
            if (d.tries == MAX_TRIES) {
                q.pending.remove();
                end(d, End.NOT_STARTED);
                return mCalls.poll();
            }
            if (mStarts < MAX_STARTS) {
                d.tries++;
                mStarts++;
                q.starting = true;
                return () -> mHost.start(q.name, d.target());
            }
        }
        return null;
    }

    private void send(Delivery<P> d) {
        if (mHost.deliver(d.broadcast, d.receiver, d.process)) {
            return;
        }
        synchronized (this) {
            Queue<P> q = mQueues.get(d.target().process());
            // It may have ended with its process meanwhile.
            if (q != null && q.active == d) {
                end(d, End.FINISHED);
            }
        }
    }
}
