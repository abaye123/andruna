package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.function.Predicate;

/** Host test of {@link DragTargets}; exits 1 on a failure. */
public final class DragTargetsTest {
    private static int sFailures;
    private static final List<String> sLog = new ArrayList<>();

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void heard(String what, String... want) {
        check(sLog.equals(List.of(want)), what + ": " + sLog);
        sLog.clear();
    }

    private static DragTargets<String> drag() {
        return drag(w -> true);
    }

    private static DragTargets<String> drag(Predicate<String> hears) {
        sLog.clear();
        return new DragTargets<>(new DragTargets.Out<>() {
            @Override
            public void started(String w, float x, float y) {
                sLog.add(w + " started " + (int) x + "," + (int) y);
            }

            @Override
            public void location(String w, float x, float y) {
                sLog.add(w + " at " + (int) x + "," + (int) y);
            }

            @Override
            public void exited(String w) {
                sLog.add(w + " exited");
            }

            @Override
            public void dropped(String w, float x, float y) {
                sLog.add(w + " drop " + (int) x + "," + (int) y);
            }

            @Override
            public void ended(String w, float x, float y, boolean result) {
                sLog.add(w + " ended " + result
                        + (result ? "" : " at " + (int) x + "," + (int) y));
            }

            @Override
            public void accepting(boolean on) {
                sLog.add("accepting " + on);
            }
        }, hears);
    }

    private static DragTargets.Window<String> window(String id, int l, int t, int r, int b) {
        return new DragTargets.Window<>(id, l, t, r, b, false, false);
    }

    private static final DragTargets.Window<String> MAIN = window("main", 0, 0, 400, 800);

    private static void aDropThatIsTaken() {
        DragTargets<String> d = drag();
        d.at(List.of(MAIN), 10, 20);
        heard("enter", "main started 10,20", "main at 10,20");
        d.recipient("main", true);
        d.recipient("main", true);
        heard("a view takes it, told once", "accepting true");
        d.at(List.of(MAIN), 11, 20);
        heard("move", "main at 11,20");
        check(!d.awaitsResult(), "nothing to answer before the drop");
        check(d.drop(List.of(MAIN), 12, 20), "the drop went to a window");
        check(d.awaitsResult(), "the drop is to be answered");
        heard("drop", "main drop 12,20");
        d.at(List.of(MAIN), 13, 20);
        d.leave();
        d.recipient("main", false);
        heard("nothing between the drop and its answer");
        check(!d.result("other", true), "another window's answer is refused");
        check(!d.ended(), "and does not end the drag");
        check(d.result("main", true), "the window answers");
        heard("end", "main ended true");
        check(d.result("main", false), "a second answer is only late");
        d.end(false);
        heard("one end");
    }

    private static void refusedLeftAndCanceled() {
        DragTargets<String> d = drag();
        d.drop(List.of(MAIN), 1, 1);
        sLog.clear();
        d.result("main", false);
        heard("a refused drop", "main ended false at 1,1");
        check(!d.awaitsResult(), "answered");

        d = drag();
        d.at(List.of(MAIN), 1, 1);
        d.recipient("main", true);
        sLog.clear();
        d.leave();
        heard("leaving", "main exited", "accepting false");
        d.leave();
        d.recipient("main", true);
        heard("an answer after it left does not count");
        d.at(List.of(MAIN), 2, 2);
        heard("back, without a second start", "main at 2,2");
        d.end(false);
        heard("canceled", "main ended false at 2,2");
        d.at(List.of(MAIN), 3, 3);
        check(!d.drop(List.of(MAIN), 3, 3), "no drop after the end");
        heard("nothing after the end");
    }

    private static void severalWindows() {
        DragTargets<String> d = drag();
        DragTargets.Window<String> popup = window("popup", 100, 100, 200, 200);
        d.at(List.of(popup, MAIN), 150, 150);
        heard("the top window has it", "main started 150,150", "popup started 50,50",
                "popup at 50,50");
        d.recipient("main", true);
        heard("a window it is not over takes nothing");
        d.at(List.of(popup, MAIN), 90, 90);
        heard("beside the popup", "popup exited", "main at 90,90");
        // A dialog appears: it hears of the drag late, and takes all of it.
        DragTargets.Window<String> dialog = new DragTargets.Window<>("dialog", 100, 300, 300,
                500, false, true);
        d.at(List.of(dialog, popup, MAIN), 10, 10);
        heard("a dialog is modal", "dialog started -90,-290", "main exited",
                "dialog at -90,-290");
        d.at(List.of(new DragTargets.Window<>("toast", 0, 0, 400, 800, true, false), dialog,
                popup, MAIN), 150, 350);
        heard("a window without touches is passed over", "toast started 150,350",
                "dialog at 50,50");
        d.end(false);
        heard("all hear the end", "main ended false at 150,350", "popup ended false at 50,250",
                "dialog ended false at 50,50", "toast ended false at 150,350");
    }

    private static void noWindow() {
        DragTargets<String> d = drag();
        d.at(List.of(), 1, 1);
        check(!d.drop(List.of(), 1, 1), "no window, no drop");
        check(d.ended(), "the drag ended");
        heard("nobody to tell");
        d = drag();
        DragTargets.Window<String> popup = window("popup", 100, 100, 200, 200);
        check(!d.drop(List.of(popup), 1, 1), "a drop beside every window");
        heard("ends the drag", "popup started -99,-99", "popup ended false at -99,-99");
    }

    /** An app's own drag, which is for the window it started in. */
    private static void onlyForOneWindow() {
        DragTargets<String> d = drag("main"::equals);
        DragTargets.Window<String> popup = window("popup", 100, 100, 200, 200);
        d.begin(List.of(popup, MAIN), 90, 95);
        heard("the start, before any move", "main started 90,95");
        d.begin(List.of(popup, MAIN), 91, 95);
        heard("one start");
        d.at(List.of(popup, MAIN), 91, 95);
        heard("a move", "main at 91,95");
        d.at(List.of(popup, MAIN), 150, 150);
        heard("the popup hears nothing and is in the way", "main exited");
        d.recipient("popup", true);
        check(!d.result("popup", true), "nor does its answer count");
        heard("it takes nothing");
        DragTargets.Window<String> moved = window("main", 50, 60, 450, 860);
        check(!d.drop(List.of(popup, moved), 150, 150), "no drop on it");
        heard("the end, where the window is now", "main ended false at 100,90");
        d.begin(List.of(popup, MAIN), 1, 1);
        heard("no start after the end");

        // The drop came before the start was answered.
        d = drag("main"::equals);
        check(d.drop(List.of(MAIN), 5, 6), "a drop without a move");
        d.begin(List.of(MAIN), 1, 1);
        heard("starts first, once", "main started 5,6", "main drop 5,6");
    }

    public static void main(String[] args) {
        aDropThatIsTaken();
        refusedLeftAndCanceled();
        severalWindows();
        noWindow();
        onlyForOneWindow();
        System.out.println(sFailures == 0 ? "DragTargetsTest: ok" : sFailures + " failures");
        System.exit(sFailures == 0 ? 0 : 1);
    }
}
