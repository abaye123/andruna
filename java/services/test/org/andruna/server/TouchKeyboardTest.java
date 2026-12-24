package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of TouchKeyboard: what sysd is asked, and what the windows hear. */
public final class TouchKeyboardTest {
    private static final ProcessRun RUN = new ProcessRun(new ProcessKey("a.b", "a.b"), 7);
    private static final ProcessRun WEB = new ProcessRun(new ProcessKey("a.b", "a.b:web"), 8);

    private final List<String> mLog = new ArrayList<>();
    private String mFocused = "activity";
    private final TouchKeyboard<String> mKeyboard = new TouchKeyboard<>(
            new TouchKeyboard.Host<String>() {
                @Override
                public void send(String line) {
                    mLog.add(line);
                }

                @Override
                public void request(String window, boolean visible) {
                    mLog.add(window + (visible ? " wants" : " lets go"));
                }

                @Override
                public void insets(ProcessRun run) {
                    TouchKeyboard.Cover c = mKeyboard.cover(run);
                    mLog.add("insets " + run.pid + (run.window == 1 ? "" : "/" + run.window) + " " + c.visible + " " + c.bottom);
                }

                @Override
                public String focused(ProcessRun run) {
                    return mFocused;
                }
            });

    private void check(String... expected) {
        if (!mLog.equals(List.of(expected))) {
            throw new AssertionError(mLog + ", expected " + List.of(expected));
        }
        mLog.clear();
    }

    private void line(boolean good, String line) {
        if (mKeyboard.apply(line.split(" ")) != good) {
            throw new AssertionError(line);
        }
    }

    private void showAndHide() {
        mKeyboard.requested(RUN, "activity", true);
        mKeyboard.requested(RUN, "activity", true);
        check("keyboard a.b a.b 7 1 show");
        line(true, "keyboard a.b a.b 7 1 shown 0");
        line(true, "keyboard a.b a.b 7 1 shown 300");
        line(true, "keyboard a.b a.b 7 1 shown 300");
        check("insets 7 true 0", "insets 7 true 300");
        mKeyboard.requested(RUN, "activity", false);
        check("keyboard a.b a.b 7 2 hide");
        line(true, "keyboard a.b a.b 7 2 hidden 0");
        check("insets 7 false 0");
    }

    private void refusedAndClosedByTheUser() {
        mKeyboard.requested(RUN, "activity", true);
        line(true, "keyboard a.b a.b 7 1 hidden 0");
        // It can ask again; an answer to the first says nothing of the second.
        check("keyboard a.b a.b 7 1 show", "activity lets go");
        mKeyboard.requested(RUN, "activity", true);
        line(true, "keyboard a.b a.b 7 1 hidden 0");
        check("keyboard a.b a.b 7 2 show");
        line(true, "keyboard a.b a.b 7 2 shown 200");
        line(true, "keyboard a.b a.b 7 2 hidden 0");
        // First the request, then the insets.
        check("insets 7 true 200", "activity lets go", "insets 7 false 0");
        // The app's own report of that is no news.
        mKeyboard.requested(RUN, "activity", false);
        check();
    }

    private void openedByTheUser() {
        line(true, "keyboard a.b a.b 7 0 shown 200");
        check("activity wants", "insets 7 true 200");
        mKeyboard.requested(RUN, "activity", true);
        check();
        mKeyboard.requested(RUN, "activity", false);
        check("keyboard a.b a.b 7 1 hide");
        // Without a window that takes keys nobody is told to want it.
        mFocused = null;
        line(true, "keyboard a.b a.b:web 8 0 shown 0");
        check("insets 8 true 0");
    }

    private void severalWindowsAndProcesses() {
        mKeyboard.requested(RUN, "activity", true);
        mKeyboard.requested(WEB, "page", true);
        line(true, "keyboard a.b a.b 7 1 shown 100");
        check("keyboard a.b a.b 7 1 show", "keyboard a.b a.b:web 8 2 show", "insets 7 true 100");
        // A dialog with no field comes over the activity.
        mKeyboard.focused(RUN, "dialog");
        check("activity lets go", "keyboard a.b a.b 7 3 hide");
        line(true, "keyboard a.b a.b 7 3 hidden 0");
        check("insets 7 false 0");
        // One with a field that asked before it was shown.
        mKeyboard.requested(RUN, "dialog", true);
        mKeyboard.focused(RUN, "dialog");
        check("keyboard a.b a.b 7 4 show");
        mKeyboard.hidden(RUN, "activity");
        check();
        mKeyboard.hidden(RUN, "dialog");
        mKeyboard.hidden(RUN, "dialog");
        check("dialog lets go", "keyboard a.b a.b 7 5 hide");
        // The process ended: a late line says nothing.
        mKeyboard.closed(WEB);
        line(true, "keyboard a.b a.b:web 8 2 hidden 0");
        check();
    }

    /** Two task windows of one process (ADR 0270). */
    private void severalTaskWindows() {
        ProcessRun second = RUN.inWindow(2);
        mKeyboard.requested(RUN, "one", true);
        mKeyboard.requested(second, "two", true);
        check("keyboard a.b a.b 7 1 show", "keyboard a.b a.b 7/2 2 show");
        line(true, "keyboard a.b a.b 7/2 2 shown 100");
        check("insets 7/2 true 100");
        if (mKeyboard.cover(RUN).visible) {
            throw new AssertionError("the other window is not covered");
        }
        // A dialog in one leaves the other's request alone.
        mKeyboard.focused(RUN, "dialog");
        check("one lets go", "keyboard a.b a.b 7 3 hide");
        mKeyboard.closed(second);
        line(true, "keyboard a.b a.b 7/2 2 hidden 0");
        check();
        mKeyboard.requested(RUN, "one", true);
        check("keyboard a.b a.b 7 4 show");
        // The process ended with both.
        mKeyboard.requested(second, "two", true);
        check("keyboard a.b a.b 7/2 5 show");
        mKeyboard.ended(RUN);
        line(true, "keyboard a.b a.b 7 4 hidden 0");
        line(true, "keyboard a.b a.b 7/2 5 hidden 0");
        check();
    }

    public static void main(String[] args) {
        new TouchKeyboardTest().showAndHide();
        new TouchKeyboardTest().refusedAndClosedByTheUser();
        new TouchKeyboardTest().openedByTheUser();
        new TouchKeyboardTest().severalWindowsAndProcesses();
        new TouchKeyboardTest().severalTaskWindows();
        TouchKeyboardTest t = new TouchKeyboardTest();
        for (String bad : new String[] {"keyboard a.b a.b 7 1 shown", "keyboard a.b a.b 7 1 open 0",
                "keyboard a.b a.b 7 1 shown -1", "keyboard a.b a.b 7 1 hidden 5",
                "keyboard a.b a.b 7 x shown 0", "keyboard a.b a.b 7 1 shown 1 2"}) {
            t.line(false, bad);
        }
        t.check();
        // More than the window has is all of it.
        TouchKeyboard.Cover c = new TouchKeyboard.Cover(true, 500);
        if (c.top(50, 1000) != 500 || c.top(600, 1000) != 600) {
            throw new AssertionError("top");
        }
        System.out.println("TouchKeyboardTest: ok");
    }
}
