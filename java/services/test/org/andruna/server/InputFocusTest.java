package org.andruna.server;

import java.util.ArrayList;
import java.util.List;

/** Host test of InputFocus: which activity's window has the focus. */
public final class InputFocusTest {
    private static final ProcessRun RUN = new ProcessRun(new ProcessKey("a.b", "a.b"), 7);
    private static final ProcessRun SECOND = RUN.inWindow(2);

    private final List<String> mLog = new ArrayList<>();
    private final InputFocus<String> mFocus = new InputFocus<>(mLog::add);

    private void check(String... expected) {
        if (!mLog.equals(List.of(expected))) {
            throw new AssertionError(mLog + ", expected " + List.of(expected));
        }
        mLog.clear();
    }

    private void open() {
        mFocus.top(RUN, "home", InputFocus.Ready.YES);
        mFocus.shown(RUN, "home", 1);
        check("input-focus a.b a.b 7 1");
    }

    /** Resumed and laid out, in either order. */
    private void bothAreNeeded() {
        mFocus.top(RUN, "home", InputFocus.Ready.NO);
        mFocus.shown(RUN, "home", 1);
        mFocus.top(RUN, "home", InputFocus.Ready.AS_BEFORE);
        check();
        mFocus.top(RUN, "home", InputFocus.Ready.YES);
        mFocus.shown(RUN, "home", 1);
        check("input-focus a.b a.b 7 1");
        // Paused for something in front of it, and back.
        mFocus.top(RUN, "home", InputFocus.Ready.AS_BEFORE);
        mFocus.top(RUN, "home", InputFocus.Ready.YES);
        check();
    }

    private void anotherOpensAndFinishes() {
        open();
        mFocus.top(RUN, "page", InputFocus.Ready.NO);
        check("input-focus a.b a.b 7 -");
        mFocus.top(RUN, "page", InputFocus.Ready.YES);
        check();
        mFocus.shown(RUN, "page", 2);
        check("input-focus a.b a.b 7 2");
        mFocus.hidden(RUN, "home", 1);
        check();
        // It finishes: its window stays for a while, but is not in front.
        mFocus.top(RUN, "home", InputFocus.Ready.NO);
        check("input-focus a.b a.b 7 -");
        mFocus.shown(RUN, "page", 2);
        mFocus.shown(RUN, "home", 1);
        check();
        mFocus.top(RUN, "home", InputFocus.Ready.YES);
        check("input-focus a.b a.b 7 1");
        mFocus.hidden(RUN, "page", 2);
        check();
    }

    private void aRelaunchedOneHasANewWindow() {
        open();
        mFocus.shown(RUN, "home", 3);
        check("input-focus a.b a.b 7 3");
        mFocus.hidden(RUN, "home", 1);
        check();
        mFocus.hidden(RUN, "home", 3);
        check("input-focus a.b a.b 7 -");
    }

    private void windowsAreApart() {
        open();
        mFocus.top(SECOND, "document", InputFocus.Ready.YES);
        mFocus.shown(SECOND, "document", 4);
        check("input-focus a.b a.b 7/2 4");
        mFocus.top(SECOND, null, InputFocus.Ready.NO);
        check("input-focus a.b a.b 7/2 -");
        mFocus.closed(SECOND);
        mFocus.hidden(SECOND, "document", 4);
        check();
        mFocus.ended(7);
        mFocus.hidden(RUN, "home", 1);
        mFocus.top(RUN, null, InputFocus.Ready.NO);
        check();
    }

    public static void main(String[] args) {
        new InputFocusTest().bothAreNeeded();
        new InputFocusTest().anotherOpensAndFinishes();
        new InputFocusTest().aRelaunchedOneHasANewWindow();
        new InputFocusTest().windowsAreApart();
        System.out.println("InputFocusTest: ok");
    }
}
