package org.andruna.server;

import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

/**
 * Whether windows are in touch mode: one state for every display, as Android
 * has it without config_perDisplayFocusEnabled, and true at the start
 * (config_defaultInTouchMode).
 *
 * <p>A window that leaves touch mode (Tab, an arrow key) or goes back to it (a
 * touch, a click) says so, and it counts, as in Android's input dispatcher,
 * when it is of the process that has the focused window or that got the last
 * input, the background driver's included. That a window got the focus may
 * be heard after what its process says, so what another process says is kept
 * until it gets the focus or input. Every open window hears of a change
 * through sysd ({@code touch-mode <0|1>}). Plain Java, so the host tests run
 * it.
 */
final class TouchMode {
    private final Consumer<String> mSend;
    private boolean mIn = true;
    /** The window that has the focus, or null. */
    private ProcessRun mFocused;
    /** The process that got the focus or input last, or null. */
    private ProcessKey mUsed;
    /** What processes said that had neither, since the last change. */
    private final Map<ProcessKey, Boolean> mWaiting = new HashMap<>();

    TouchMode(Consumer<String> send) {
        mSend = send;
    }

    /** Whether new windows start in touch mode. */
    synchronized boolean in() {
        return mIn;
    }

    /** A window of {@code process} changed to {@code in}. */
    synchronized void set(ProcessKey process, boolean in) {
        if (process.equals(mUsed) || (mFocused != null && process.equals(mFocused.key))) {
            mWaiting.remove(process);
            change(in);
        } else {
            mWaiting.put(process, in);
        }
    }

    /** Windows gave the window {@code run} the focus, or took it. */
    synchronized void focus(ProcessRun run, boolean focused) {
        ProcessRun window = run.anyRun();
        if (focused) {
            mFocused = window;
            used(run);
        } else if (window.equals(mFocused)) {
            mFocused = null;
        }
    }

    /** The window {@code run} gets input or the focus. */
    synchronized void used(ProcessRun run) {
        mUsed = run.key;
        Boolean in = mWaiting.remove(run.key);
        if (in != null) {
            change(in);
        }
    }

    private void change(boolean in) {
        if (in != mIn) {
            mIn = in;
            mWaiting.clear();
            mSend.accept("touch-mode " + (in ? 1 : 0));
        }
    }
}
