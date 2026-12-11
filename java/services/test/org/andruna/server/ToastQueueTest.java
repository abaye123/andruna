package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of {@link ToastQueue}; exits 1 on a failure. */
public final class ToastQueueTest {
    private static int sFailures;

    private static void check(List<String> got, String what, String... want) {
        if (!got.equals(List.of(want))) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got);
        }
        got.clear();
    }

    private static final List<String> sLog = new ArrayList<>();
    private static final List<Runnable> sTimers = new ArrayList<>();

    private static ToastQueue.Toast toast(String pkg, String name, boolean shows) {
        return new ToastQueue.Toast(pkg, name, 2000) {
            @Override
            boolean show() {
                sLog.add("show " + name);
                return shows;
            }

            @Override
            void hide(boolean early) {
                sLog.add((early ? "cancel " : "hide ") + name);
            }
        };
    }

    public static void main(String[] args) {
        ToastQueue q = new ToastQueue((ms, task) -> sTimers.add(task));
        q.enqueue(toast("a", "1", true));
        q.enqueue(toast("a", "2", false));
        q.enqueue(toast("b", "3", true));
        check(sLog, "one shows at a time", "show 1");
        sTimers.remove(0).run();
        check(sLog, "one that cannot be shown is skipped", "hide 1", "show 2", "show 3");
        q.enqueue(toast("b", "4", true));
        q.cancel("b", "3");
        check(sLog, "a cancelled one makes room", "cancel 3", "show 4");
        // The timer of the cancelled one does not end its successor.
        sTimers.remove(0).run();
        check(sLog, "a late timer");
        sTimers.remove(0).run();
        check(sLog, "the end", "hide 4");

        int queued = 0;
        for (int i = 0; i < 8; i++) {
            queued += q.enqueue(toast("a", "n" + i, true)) ? 1 : 0;
        }
        check(new ArrayList<>(List.of("" + queued)), "at most five of a package", "5");
        boolean again = q.enqueue(toast("a", "n2", true));
        boolean other = q.enqueue(toast("b", "5", true));
        check(new ArrayList<>(List.of(again + " " + other)), "a queued one again, another package",
                "true true");
        sLog.clear();
        q.cancel("a", "n3");
        check(sLog, "a waiting one goes silently");
        q.forget("a");
        check(sLog, "a package's toasts go", "cancel n0", "show 5");
        System.out.println("toast queue, " + sFailures + " failures");
        if (sFailures != 0) {
            System.exit(1);
        }
    }
}
