package org.andruna.server;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Random;
import java.util.Set;

/**
 * Host test of {@link BroadcastQueues}: processes do not wait for each
 * other, ordered broadcasts go to one receiver at a time, starts that are
 * slow or fail, ends of processes, and the groups that replace older ones.
 * Run by {@code python java/services/build.py --test}; exits 1 on a
 * failure.
 */
public final class BroadcastQueuesTest {
    private static final long TIMEOUT = 100;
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

    /** A process: its package and which one of the package it is. */
    private static final class Proc {
        final String name;

        Proc(String name) {
            this.name = name;
        }
    }

    private static final class Target implements BroadcastQueues.Receiver<Proc> {
        final String name;
        final String process;
        final Proc owner;

        /** A manifest receiver: "process/name". */
        Target(String component) {
            this(component, null);
        }

        Target(String component, Proc owner) {
            this.process = component.substring(0, component.indexOf('/'));
            this.name = component;
            this.owner = owner;
        }

        @Override
        public String process() {
            return process;
        }

        @Override
        public Proc owner() {
            return owner;
        }

        @Override
        public boolean same(BroadcastQueues.Receiver<Proc> other) {
            return other instanceof Target t && t.name.equals(name) && t.owner == owner;
        }
    }

    private static final class Sent extends BroadcastQueues.Broadcast<Proc> {
        final String action;

        Sent(String action, boolean ordered, boolean replace, boolean recent,
                List<Target> targets) {
            super(targets, ordered, replace, recent, "start");
            this.action = action;
        }

        @Override
        boolean sameGroup(BroadcastQueues.Broadcast<Proc> older) {
            return ((Sent) older).action.split("#")[0].equals(action.split("#")[0]);
        }
    }

    /** The processes and what reached them; the clock stands still unless moved. */
    private static final class World implements BroadcastQueues.Host<Proc> {
        final BroadcastQueues<Proc> queues = new BroadcastQueues<>(this, TIMEOUT);
        final Map<String, Proc> running = new HashMap<>();
        final List<String> log = new ArrayList<>();
        final List<String> starts = new ArrayList<>();
        long now;
        long next;

        Proc run(String name) {
            Proc p = new Proc(name);
            running.put(name, p);
            return p;
        }

        void pump() {
            next = queues.run(now);
        }

        void send(String action, String... receivers) {
            send(action, false, false, false, targets(receivers));
        }

        void ordered(String action, String... receivers) {
            send(action, true, false, false, targets(receivers));
        }

        void send(String action, boolean ordered, boolean replace, boolean recent,
                List<Target> targets) {
            queues.enqueue(new Sent(action, ordered, replace, recent, targets));
            pump();
        }

        void finish(String process, String result) {
            finish(running.get(process), result, false);
        }

        void finish(Proc p, String result, boolean abort) {
            queues.finished(p, result, abort);
            pump();
        }

        void started(String name, boolean ok) {
            if (ok) {
                run(name);
            }
            queues.started(name, ok);
            pump();
        }

        void died(String name) {
            queues.died(name, running.remove(name));
            pump();
        }

        /** What happened since the last call. */
        List<String> events() {
            List<String> l = new ArrayList<>(log);
            log.clear();
            return l;
        }

        @Override
        public Proc running(String name) {
            return running.get(name);
        }

        @Override
        public void start(String name, BroadcastQueues.Receiver<Proc> first) {
            starts.add(name);
            log.add("start " + name);
        }

        @Override
        public boolean deliver(BroadcastQueues.Broadcast<Proc> b, int receiver, Proc process) {
            Target t = (Target) b.receivers.get(receiver);
            check(process != null && process.name.equals(t.process), "the process of " + t.name);
            log.add(((Sent) b).action + " to " + t.name + (b.ordered ? " after " + b.result : ""));
            // A registered receiver of an unordered one reports nothing.
            return b.ordered || t.owner == null;
        }

        @Override
        public void ended(BroadcastQueues.Broadcast<Proc> b, int receiver, Proc process,
                BroadcastQueues.End end) {
            if (end != BroadcastQueues.End.FINISHED) {
                log.add(((Sent) b).action + " " + ((Target) b.receivers.get(receiver)).name
                        + " " + end);
            }
        }

        @Override
        public void done(BroadcastQueues.Broadcast<Proc> b) {
            if (b.ordered) {
                log.add(((Sent) b).action + " done " + b.result);
            }
        }
    }

    private static List<Target> targets(String... receivers) {
        List<Target> l = new ArrayList<>();
        for (String r : receivers) {
            l.add(new Target(r));
        }
        return l;
    }

    public static void main(String[] args) {
        oneProcessAtATime();
        startsHoldOnlyTheirQueue();
        failedStarts();
        orderedBroadcasts();
        timeouts();
        deaths();
        replacePending();
        mostRecent();
        registered();
        random();
        if (sFailures > 0) {
            System.out.println(sFailures + " failures");
            System.exit(1);
        }
        System.out.println("BroadcastQueuesTest ok");
    }

    private static void oneProcessAtATime() {
        World w = new World();
        w.run("a");
        w.run("b");
        w.send("1", "a/r", "b/r");
        w.send("2", "a/r", "b/r");
        same(w.events(), List.of("1 to a/r", "1 to b/r"), "one per process");
        w.finish("b", null);
        same(w.events(), List.of("2 to b/r"), "b goes on while a works");
        w.finish("a", null);
        same(w.events(), List.of("2 to a/r"), "in order in a");
        w.finish("a", null);
        w.finish("b", null);
        w.finish("b", null);
        same(w.events(), List.of(), "a late finish is nobody's");
        same(w.next, BroadcastQueues.NEVER, "nothing to wait for");
    }

    private static void startsHoldOnlyTheirQueue() {
        World w = new World();
        w.run("a");
        w.send("1", "slow/r", "a/r");
        w.send("2", "a/r", "slow/r");
        same(w.events(), List.of("start slow", "1 to a/r"), "a does not wait for the start");
        w.finish("a", null);
        same(w.events(), List.of("2 to a/r"), "nor for the next one");
        w.started("slow", true);
        same(w.events(), List.of("1 to slow/r"), "once, when it runs");
        w.finish("slow", null);
        same(w.events(), List.of("2 to slow/r"), "then the rest");
        same(w.starts, List.of("slow"), "started once");

        // Not every process of an implicit broadcast at once.
        w = new World();
        w.run("z");
        w.send("3", "a/r", "b/r", "c/r", "z/r");
        same(w.events(), List.of("start a", "start b", "3 to z/r"), "two starts at a time");
        w.started("b", true);
        same(w.events(), List.of("3 to b/r", "start c"), "then the next start");
    }

    private static void failedStarts() {
        World w = new World();
        Proc old = new Proc("a");
        w.send("1", "a/r");
        w.ordered("2", "a/r", "b/r");
        w.run("b");
        w.started("a", false);
        same(w.events(), List.of("start a", "1 a/r NOT_STARTED", "2 a/r NOT_STARTED",
                "2 to b/r after start"), "what waited is dropped; the ordered one goes on");
        w.finish("b", "b");
        same(w.events(), List.of("2 done b"), "its result");
        w.send("3", "a/r");
        same(w.events(), List.of("start a"), "the next one tries again");
        // It runs, but ends before it got the broadcast, again and again.
        for (int i = 0; i < 5; i++) {
            w.queues.started("a", true);
            w.queues.died("a", old);
            w.pump();
        }
        same(w.events(), List.of("start a", "3 a/r NOT_STARTED"), "not started forever");
    }

    private static void orderedBroadcasts() {
        World w = new World();
        w.run("a");
        w.run("b");
        w.run("c");
        w.ordered("1", "a/r", "b/r", "a/s");
        w.send("2", "b/r", "c/r");
        same(w.events(), List.of("1 to a/r after start", "2 to c/r"),
                "b waits for its turn, c does not");
        w.finish("a", "one");
        same(w.events(), List.of("1 to b/r after one"), "the result goes on");
        w.finish("b", "two");
        same(w.events(), List.of("1 to a/s after two", "2 to b/r"), "then the rest");
        w.finish("a", "three");
        same(w.events(), List.of("1 done three"), "the last result");

        w = new World();
        w.run("a");
        w.run("b");
        w.ordered("3", "a/r", "b/r");
        w.events();
        w.finish(w.running.get("a"), "stop", true);
        same(w.events(), List.of("3 b/r ABORTED", "3 done stop"), "aborted");
        w.ordered("4");
        same(w.events(), List.of("4 done start"), "no receiver: the sender's own result");

        // Two that cross: neither waits for the other.
        w.ordered("5", "a/r", "b/r");
        w.ordered("6", "b/r", "a/r");
        w.finish("a", "x");
        w.finish("b", "x");
        w.finish("b", "x");
        w.finish("a", "x");
        check(w.events().contains("6 done x"), "both reach their end");
    }

    private static void timeouts() {
        World w = new World();
        w.run("a");
        w.ordered("1", "a/r", "a/s");
        same(w.next, TIMEOUT, "looks again at the deadline");
        w.now = TIMEOUT - 1;
        w.pump();
        same(w.events(), List.of("1 to a/r after start"), "not early");
        w.now = TIMEOUT;
        w.pump();
        same(w.events(), List.of("1 a/r TIMED_OUT", "1 to a/s after start"),
                "skipped, its result kept out");
        same(w.next, 2 * TIMEOUT, "a deadline of its own");
    }

    private static void deaths() {
        World w = new World();
        Proc a = w.run("a");
        w.run("b");
        Target registered = new Target("a/reg", a);
        w.ordered("1", "a/r", "b/r");
        w.send("2", false, false, false, List.of(registered, new Target("a/r")));
        w.events();
        w.died("a");
        same(w.events(), List.of("1 a/r DIED", "2 a/reg DIED", "start a", "1 to b/r after start"),
                "no wait for a dead receiver; the manifest one starts its process again");
        w.started("a", true);
        same(w.events(), List.of("2 to a/r"), "in the new process");
        // The old process's end is told late.
        w.queues.died("a", a);
        w.pump();
        same(w.events(), List.of(), "the new one is not meant");
        w.send("3", "a/r");
        w.queues.forget("a"::equals);
        w.pump();
        same(w.events(), List.of("2 a/r DIED", "3 a/r DIED"), "a removed package");

        // A package with two processes goes with both; another one stays.
        w = new World();
        w.run("a");
        w.run("a:p");
        w.run("b");
        w.send("4", "a/r", "a:p/r", "b/r");
        w.events();
        w.queues.forget(n -> n.startsWith("a"));
        w.pump();
        same(w.events(), List.of("4 a/r DIED", "4 a:p/r DIED"), "both processes");

        // A stop ends what was sent before it, not what was sent since.
        w = new World();
        Target before = new Target("a/r");
        w.send("5", false, false, false, List.of(before));
        same(w.events(), List.of("start a"), "for the first");
        w.send("6", "a/r");
        w.queues.stopped(x -> x == before);
        w.queues.started("a", true);
        w.pump();
        same(w.events(), List.of("5 a/r DIED", "start a"), "a start of its own");
    }

    private static void replacePending() {
        World w = new World();
        w.run("a");
        w.run("b");
        w.send("time#1", "a/r", "b/r");
        w.finish("b", null);
        w.send("time#2", "a/r", "b/r");
        w.send("other", "a/r");
        w.events();
        w.send("time#3", false, true, false, targets("a/r", "a/s", "b/r"));
        same(w.events(), List.of("time#2 a/r REPLACED"), "only what is not delivered yet");
        w.finish("a", null);
        same(w.events(), List.of("time#3 to a/r"), "in the place of the older one");
        w.finish("a", null);
        same(w.events(), List.of("other to a/r"), "then what came between");
        w.finish("a", null);
        same(w.events(), List.of("time#3 to a/s"), "a receiver without an older one");
        w.ordered("time#4", "a/r");
        w.send("time#5", false, true, false, targets("a/r"));
        w.events();
        w.finish("a", null);
        w.finish("a", null);
        same(w.events(), List.of("time#4 to a/r after start", "time#4 done null",
                "time#5 to a/r"), "ordered ones are not replaced");
    }

    private static void mostRecent() {
        World w = new World();
        w.run("a");
        w.run("b");
        w.send("level#1", "a/r", "b/r");
        w.send("level#2", "a/r", "b/r");
        w.ordered("level#3", "a/r", "a/s");
        w.ordered("level#4", "a/r", "c/r");
        w.events();
        w.send("level#5", false, false, true, targets("a/r", "a/s"));
        same(w.events(), List.of("level#2 a/r REPLACED", "level#3 a/r REPLACED",
                "level#3 a/s REPLACED", "level#3 done start"),
                "older ones this one's receivers wait for; an ordered one only whole");
        w.finish("a", null);
        same(w.events(), List.of("level#4 to a/r after start"), "the one left");
    }

    private static void registered() {
        World w = new World();
        Proc a = w.run("a");
        Target r = new Target("a/reg", a);
        w.send("1", false, false, false, List.of(r));
        w.send("2", false, false, false, List.of(r));
        same(w.events(), List.of("1 to a/reg", "2 to a/reg"), "no end is waited for");
        same(w.next, BroadcastQueues.NEVER, "no deadline");
        w.send("3", "a/r");
        w.send("4", false, false, false, List.of(r));
        same(w.events(), List.of("3 to a/r"), "its order is kept");
        w.finish("a", null);
        same(w.events(), List.of("4 to a/reg"), "after the manifest receiver");
    }

    /**
     * Many broadcasts and events in a random order: every ordered one ends
     * once, each receiver gets each broadcast at most once and in the order
     * sent, and nothing is left over.
     */
    private static void random() {
        String[] names = {"a", "b", "c", "d"};
        for (int seed = 0; seed < 2000; seed++) {
            Random rnd = new Random(seed);
            World w = new World();
            int sent = 0;
            int ordered = 0;
            for (int step = 0; step < 60; step++) {
                String p = names[rnd.nextInt(names.length)];
                switch (rnd.nextInt(6)) {
                    case 0:
                    case 1: {
                        List<String> to = new ArrayList<>();
                        for (String n : names) {
                            if (rnd.nextBoolean()) {
                                to.add(rnd.nextInt(to.size() + 1), n + "/r");
                            }
                        }
                        boolean o = rnd.nextBoolean();
                        ordered += o ? 1 : 0;
                        w.send(String.valueOf(sent++), o, false, false,
                                targets(to.toArray(new String[0])));
                        break;
                    }
                    case 2:
                        if (w.running.containsKey(p)) {
                            w.finish(p, "r" + step);
                        }
                        break;
                    case 3:
                        if (w.starts.remove(p)) {
                            w.started(p, rnd.nextInt(3) > 0);
                        }
                        break;
                    case 4:
                        if (w.running.containsKey(p)) {
                            w.died(p);
                        }
                        break;
                    default:
                        w.now += rnd.nextInt((int) TIMEOUT);
                        w.pump();
                        break;
                }
            }
            // Everything answers in the end.
            for (int i = 0; i < 2000 && (w.next != BroadcastQueues.NEVER
                    || !w.starts.isEmpty()); i++) {
                for (String p : new ArrayList<>(w.starts)) {
                    w.starts.remove(p);
                    w.started(p, true);
                }
                for (String p : new ArrayList<>(w.running.keySet())) {
                    w.finish(p, "end");
                }
            }
            int done = 0;
            Map<String, Integer> last = new HashMap<>();
            Set<String> seen = new HashSet<>();
            for (String e : w.log) {
                String[] t = e.split(" ");
                if (t[1].equals("done")) {
                    done++;
                } else if (t[1].equals("to")) {
                    check(seen.add(t[0] + t[2]), "seed " + seed + ": twice: " + e);
                    Integer before = last.put(t[2], Integer.parseInt(t[0]));
                    check(before == null || before < Integer.parseInt(t[0]),
                            "seed " + seed + ": out of order: " + e);
                }
            }
            same(done, ordered, "seed " + seed + ": the ordered ones that ended");
            if (sFailures > 0) {
                System.out.println(Arrays.toString(w.log.toArray()));
                return;
            }
        }
    }
}
