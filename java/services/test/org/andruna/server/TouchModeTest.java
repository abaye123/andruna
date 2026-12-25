package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of TouchMode: who may change it, and who hears of it. */
public final class TouchModeTest {
    private static final ProcessRun A = new ProcessRun(new ProcessKey("a.b", "a.b"), 7);
    private static final ProcessRun B = new ProcessRun(new ProcessKey("c.d", "c.d"), 8);

    private final List<String> mLog = new ArrayList<>();
    private final TouchMode mMode = new TouchMode(mLog::add);

    private void check(boolean in, String... said) {
        if (mMode.in() != in || !mLog.equals(List.of(said))) {
            throw new AssertionError(mMode.in() + " " + mLog + ", expected " + in + " "
                    + List.of(said));
        }
        mLog.clear();
    }

    /** Only the focused window's process; each change is told once. */
    private void theFocusedOne() {
        check(true);
        mMode.focus(A, true);
        mMode.set(B.key, false);
        check(true);
        mMode.set(A.key, false);
        mMode.set(A.key, false);
        check(false, "touch-mode 0");
        mMode.set(B.key, true);
        check(false);
    }

    /** The one used last keeps the right to it, as on Android, until another is used. */
    private void theOneUsedLast() {
        mMode.focus(A, true);
        mMode.focus(A, false);
        mMode.set(A.key, false);
        check(false, "touch-mode 0");
        mMode.focus(B, true);
        mMode.set(A.key, true);
        check(false);
    }

    /** The driver's input to a window that is not in front, beside the focused one. */
    private void injected() {
        mMode.focus(A, true);
        mMode.used(B);
        mMode.set(B.key, false);
        check(false, "touch-mode 0");
        mMode.set(A.key, true);
        check(true, "touch-mode 1");
    }

    /** A process speaks before its window is known to have the focus. */
    private void theFocusIsHeardLater() {
        mMode.focus(A, true);
        mMode.set(B.key, false);
        check(true);
        mMode.focus(A, false);
        mMode.focus(B, true);
        check(false, "touch-mode 0");
    }

    /** What was said before a change is over: every window was told. */
    private void saidBeforeAChange() {
        mMode.focus(A, true);
        mMode.set(B.key, false);
        mMode.set(A.key, false);
        mMode.set(A.key, true);
        check(true, "touch-mode 0", "touch-mode 1");
        mMode.focus(B, true);
        check(true);
    }

    /** One window of a process loses the focus after another one got it. */
    private void twoWindows() {
        ProcessRun second = A.inWindow(2);
        mMode.focus(A, true);
        mMode.focus(second, true);
        mMode.focus(A, false);
        mMode.used(B);
        mMode.set(A.key, false);
        check(false, "touch-mode 0");
    }

    public static void main(String[] args) {
        new TouchModeTest().theFocusedOne();
        new TouchModeTest().theOneUsedLast();
        new TouchModeTest().injected();
        new TouchModeTest().theFocusIsHeardLater();
        new TouchModeTest().saidBeforeAChange();
        new TouchModeTest().twoWindows();
        System.out.println("touch mode: ok");
    }
}
