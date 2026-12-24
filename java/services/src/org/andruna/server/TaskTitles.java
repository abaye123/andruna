package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.util.Base64;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.function.Consumer;

/**
 * The titles and icons of task windows, as the apps name their tasks
 * ({@code ActivityManager.TaskDescription}, ADR 0270). sysd gets
 * {@code @andruna task-title <run> <label|-> <icon|->} at each change: the
 * label is UTF-8 in hex and the icon a PNG in base64; {@code -} is the app's
 * own. Plain Java, so it is tested on the host (AppWindowsTest).
 */
final class TaskTitles {
    /** The longest label told, in characters: a title bar shows no more. */
    static final int MAX_LABEL = 200;
    /** The largest icon told: a line of sysd's has 64 KiB. */
    static final int MAX_ICON = 40 * 1024;
    private static final String NONE = "- -";

    private final Consumer<String> mSink;
    /** What sysd was told last, by window. */
    private final Map<ProcessRun, String> mTold = new HashMap<>();

    /** Sends reply lines (without the prefix) to {@code sink}. */
    TaskTitles(Consumer<String> sink) {
        mSink = sink;
    }

    /** The task in {@code run} is called {@code label} (or null) and has the PNG {@code icon}. */
    synchronized void report(ProcessRun run, String label, byte[] icon) {
        String text = label == null ? "" : label.strip();
        if (text.length() > MAX_LABEL) {
            // Not half of a pair.
            int end = Character.isHighSurrogate(text.charAt(MAX_LABEL - 1)) ? MAX_LABEL - 1
                    : MAX_LABEL;
            text = text.substring(0, end);
        }
        String words = (text.isEmpty() ? "-"
                : HexFormat.of().formatHex(text.getBytes(StandardCharsets.UTF_8))) + " "
                + (icon == null || icon.length == 0 || icon.length > MAX_ICON ? "-"
                        : Base64.getEncoder().encodeToString(icon));
        if (!words.equals(mTold.getOrDefault(run, NONE))) {
            mTold.put(run, words);
            mSink.accept("task-title " + run.words() + " " + words);
        }
    }

    /** The window is gone; the next one of the process has the app's title. */
    synchronized void closed(ProcessRun run) {
        mTold.remove(run);
    }

    /** The process {@code pid} ended. */
    synchronized void ended(int pid) {
        mTold.keySet().removeIf(w -> w.pid == pid);
    }
}
