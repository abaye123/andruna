package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of ProcessKey, ProcessRun, ProcessTable and ProcessRuns. */
public final class ProcessTableTest {
    private static final class Proc implements ProcessTable.Process {
        final ProcessKey key;
        final int pid;

        Proc(String packageName, String processName, int pid) {
            this.key = new ProcessKey(packageName, processName);
            this.pid = pid;
        }

        @Override
        public ProcessKey key() {
            return key;
        }

        @Override
        public int pid() {
            return pid;
        }

        @Override
        public boolean isMain() {
            return key.processName.indexOf(':') < 0;
        }
    }

    private static void same(Object got, Object want, String what) {
        if (!String.valueOf(got).equals(String.valueOf(want))) {
            throw new AssertionError(what + ": " + got + ", expected " + want);
        }
    }

    private static List<Integer> pids(List<Proc> l) {
        List<Integer> out = new ArrayList<>();
        l.forEach(p -> out.add(p.pid));
        return out;
    }

    public static void main(String[] args) {
        keys();
        noneOneAndSeveral();
        aLateEndLeavesTheSuccessor();
        runs();
        System.out.println("ProcessTableTest: ok");
    }

    private static void keys() {
        ProcessKey k = new ProcessKey("a.b", "a.b:push");
        same(ProcessKey.parse(k.toString()).equals(k), true, "written and read");
        // Two packages can name a process alike.
        same(new ProcessKey("a.b", "x.y").equals(new ProcessKey("c.d", "x.y")), false, "names");
        ProcessRun r = ProcessRun.parse("window a.b a.b:push 7 1".split(" "), 1);
        same(r.words(), "a.b a.b:push 7", "words");
        same(r.equals(new ProcessRun(k, 7)), true, "same run");
        same(r.equals(new ProcessRun(k, 8)), false, "another run");
        ProcessRun w = ProcessRun.parse("window a.b a.b:push 7/3 1".split(" "), 1);
        same(w.words(), "a.b a.b:push 7/3", "the words of another window");
        same(w.equals(r), false, "another window");
        same(w.process().equals(r), true, "of the same run");
        same(w.anyRun().equals(ProcessRun.parse("w a.b a.b:push 8/3".split(" "), 1).anyRun()),
                true, "the same window of the next run");
        for (String bad : new String[] {"window a.b 7", "window a.b a.b x", "window",
                "window a.b a.b 7/", "window a.b a.b 7/1", "window a.b a.b 7/x",
                "window a.b a.b /2"}) {
            try {
                ProcessRun.parse(bad.split(" "), 1);
            } catch (NumberFormatException e) {
                continue;
            }
            throw new AssertionError(bad);
        }
    }

    private static void noneOneAndSeveral() {
        ProcessTable<Proc> t = new ProcessTable<>();
        same(t.main("a.b"), null, "none");
        same(pids(t.of("a.b")), "[]", "none of it");
        same(t.byPid(1), null, "no pid");
        t.put(new Proc("a.b", "a.b:z", 3));
        same(t.main("a.b"), null, "another process is not the main one");
        t.put(new Proc("a.b", "a.b", 1));
        t.put(new Proc("a.b", "a.b:c", 2));
        t.put(new Proc("c.d", "c.d", 4));
        same(t.main("a.b").pid, 1, "main");
        same(pids(t.of("a.b")), "[1, 2, 3]", "the main one first");
        same(pids(t.of("c.d")), "[4]", "another package");
        same(t.values().size(), 4, "all");
        same(t.byPid(2).key, "a.b/a.b:c", "by pid");
        // A process is not reached by the name of another one.
        same(t.run(new ProcessKey("a.b", "a.b:c"), 1), null, "another process");
        same(t.run(new ProcessKey("c.d", "a.b"), 1), null, "another package");
        same(t.run(new ProcessKey("a.b", "a.b"), 1).pid, 1, "its own");
        // One ends: its siblings stay.
        t.removePid(2);
        same(pids(t.of("a.b")), "[1, 3]", "one ended");
    }

    private static void aLateEndLeavesTheSuccessor() {
        ProcessTable<Proc> t = new ProcessTable<>();
        Proc old = new Proc("a.b", "a.b", 1);
        t.put(old);
        t.put(new Proc("a.b", "a.b", 9));
        same(t.remove(old), false, "a late end");
        t.removePid(1);
        same(t.main("a.b").pid, 9, "the successor");
        same(t.run(old.key, 1), null, "a late line");
    }

    private static void runs() {
        ProcessRuns r = new ProcessRuns();
        ProcessRun first = new ProcessRun(new ProcessKey("a.b", "a.b"), 7);
        same(r.of(7), null, "none");
        r.attached(first, 1);
        same(r.of(7), "a.b/a.b 7", "attached");
        // Windows gives the id again before the end of the first is told.
        r.attached(new ProcessRun(new ProcessKey("c.d", "c.d"), 7), 2);
        r.ended(7, 1);
        same(r.of(7), "c.d/c.d 7", "a late end");
        r.ended(7, 2);
        r.ended(7, 2);
        same(r.of(7), null, "ended");
    }
}
