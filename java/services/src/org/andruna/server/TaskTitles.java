package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.util.Base64;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.function.Supplier;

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

    /** How long a report waits for more of the same window. */
    static final long DELAY_MS = 50;

    /** What a window is called, not told yet. */
    private static final class Pending {
        String label;
        Supplier<byte[]> icon;
        int changes;
    }

    private final Consumer<String> mSink;
    private final Consumer<Runnable> mLater;
    /** What sysd was told last, by window. */
    private final Map<ProcessRun, String> mTold = new HashMap<>();
    private final Map<ProcessRun, Pending> mPending = new HashMap<>();

    /** Sends reply lines (without the prefix) to {@code sink}, from a thread of its own. */
    TaskTitles(Consumer<String> sink) {
        this(sink, later());
    }

    /** {@code later} runs a task a little later, one at a time and in order. */
    TaskTitles(Consumer<String> sink, Consumer<Runnable> later) {
        mSink = sink;
        mLater = later;
    }

    private static Consumer<Runnable> later() {
        ScheduledExecutorService timer = Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, "andruna-task-titles");
            t.setDaemon(true);
            return t;
        });
        return r -> timer.schedule(r, DELAY_MS, TimeUnit.MILLISECONDS);
    }

    /**
     * The task in {@code run} is called {@code label} (or null) and has the
     * icon {@code icon}, a PNG that is made when it is told (or null). Of the
     * reports within {@link #DELAY_MS} the last one is told.
     */
    void report(ProcessRun run, String label, Supplier<byte[]> icon) {
        Pending p;
        synchronized (this) {
            p = mPending.get(run);
            boolean waits = p != null;
            if (!waits) {
                p = new Pending();
                mPending.put(run, p);
            }
            p.label = label;
            p.icon = icon;
            p.changes++;
            if (waits) {
                return;
            }
        }
        Pending first = p;
        mLater.accept(() -> tell(run, first));
    }

    private void tell(ProcessRun run, Pending p) {
        String label;
        Supplier<byte[]> icon;
        int changes;
        synchronized (this) {
            label = p.label;
            icon = p.icon;
            changes = p.changes;
        }
        byte[] png = icon == null ? null : icon.get();
        synchronized (this) {
            if (mPending.get(run) != p) {
                // The window is gone.
                return;
            }
            if (p.changes == changes) {
                mPending.remove(run);
                send(run, label, png);
                return;
            }
        }
        mLater.accept(() -> tell(run, p));
    }

    private void send(ProcessRun run, String label, byte[] icon) {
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
        mPending.remove(run);
    }

    /** The process {@code pid} ended. */
    synchronized void ended(int pid) {
        mTold.keySet().removeIf(w -> w.pid == pid);
        mPending.keySet().removeIf(w -> w.pid == pid);
    }
}
