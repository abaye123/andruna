package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * A file a service keeps across runs of the system server, written by the
 * {@link StateWriter}: the whole content to {@code <name>.new}, synced, and
 * renamed over the file, so that a reader finds the old or the new one and
 * never a part. What a service changed is in its memory at once and on disk
 * soon after; {@link #sync} is for what must not be lost once it was told.
 */
final class StateFile {
    /** What a file gets, as it is when the writer comes to it. */
    interface Content {
        byte[] get() throws IOException;
    }

    /** How long {@link #sync} waits for the disk. */
    private static final long SYNC_MS = 30_000;
    /** Another process (a virus scanner) can have a file open for a moment. */
    private static final int ATTEMPTS = 4;
    private static final long ATTEMPT_MS = 50;
    /** A write that took longer says what it waited for. */
    private static final long SLOW_NS = 1_000_000_000L;

    private final File mFile;
    private final StateWriter mWriter;
    /** What was last written, to leave out a write that changes nothing; the writer's. */
    private byte[] mOnDisk;
    /** The failure of the last write, told once until one succeeds. */
    private volatile Exception mError;

    /** {@code file}; null keeps nothing. */
    StateFile(File file) {
        this(file, StateWriter.SYSTEM);
    }

    StateFile(File file, StateWriter writer) {
        mFile = file;
        mWriter = writer;
    }

    /**
     * The content, or null without a readable file. A file that earlier
     * versions left as {@code <name>.new} alone (they removed the old file
     * before the rename) is read too; its reader must refuse a cut one.
     */
    byte[] read() {
        return mFile == null ? null : read(mFile.exists() ? mFile : fresh());
    }

    /** The file's lines; null without a readable file. */
    String[] readLines() {
        byte[] b = mFile == null ? null : read(mFile);
        return b != null ? new String(b, StandardCharsets.UTF_8).split("\r?\n", -1) : null;
    }

    private static byte[] read(File file) {
        if (!file.isFile()) {
            return null;
        }
        try {
            return Files.readAllBytes(file.toPath());
        } catch (IOException e) {
            System.err.println("cannot read " + file + ": " + e);
            return null;
        }
    }

    /**
     * The state changed: {@code content} is asked for it when the file's
     * turn comes, and may be asked once for several changes.
     */
    void write(Content content) {
        if (mFile != null) {
            mWriter.write(this, content);
        }
    }

    /**
     * Waits until what was given to {@link #write} is on disk. Not called
     * with the lock held that the content needs.
     */
    void sync() throws IOException {
        if (mFile == null) {
            return;
        }
        CountDownLatch done = new CountDownLatch(1);
        mWriter.after(done::countDown);
        try {
            if (!done.await(SYNC_MS, TimeUnit.MILLISECONDS)) {
                throw new IOException(mFile + " is not written yet");
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new IOException("interrupted", e);
        }
        Exception e = mError;
        if (e != null) {
            throw new IOException("cannot write " + mFile, e);
        }
    }

    /**
     * Calls {@code then} once what was given to {@link #write} is on disk:
     * for readers of the file itself. At once when nothing is kept.
     */
    void whenKept(Runnable then) {
        if (mFile == null) {
            then.run();
        } else {
            mWriter.whenKept(then);
        }
    }

    private File fresh() {
        return new File(mFile.getPath() + ".new");
    }

    /** On the writer's thread; false when the file could not be replaced. */
    boolean replace(Content content) {
        try {
            byte[] b = content.get();
            if (Arrays.equals(b, mOnDisk)) {
                mError = null;
                return true;
            }
            for (int left = ATTEMPTS - 1;; left--) {
                try {
                    replace(b);
                    break;
                } catch (IOException e) {
                    if (left == 0) {
                        throw e;
                    }
                    Thread.sleep(ATTEMPT_MS);
                }
            }
            mOnDisk = b;
        } catch (IOException | RuntimeException | InterruptedException e) {
            if (mError == null) {
                System.err.println("cannot write " + mFile + " (tried again later): " + e);
            }
            mError = e;
            return false;
        }
        mError = null;
        return true;
    }

    private void replace(byte[] b) throws IOException {
        File dir = mFile.getParentFile();
        if (dir != null) {
            dir.mkdirs();
        }
        File tmp = fresh();
        long start = System.nanoTime();
        long written;
        long synced;
        try (FileOutputStream f = new FileOutputStream(tmp)) {
            f.write(b);
            written = System.nanoTime();
            f.getFD().sync();
            synced = System.nanoTime();
        }
        long closed = System.nanoTime();
        // rename(2): the old file is there until the new one is.
        Files.move(tmp.toPath(), mFile.toPath(), StandardCopyOption.ATOMIC_MOVE,
                StandardCopyOption.REPLACE_EXISTING);
        long end = System.nanoTime();
        if (end - start > SLOW_NS) {
            System.err.println("slow disk: " + mFile + " create and write "
                    + (written - start) / 1_000_000 + " ms, sync "
                    + (synced - written) / 1_000_000 + " ms, close "
                    + (closed - synced) / 1_000_000 + " ms, rename "
                    + (end - closed) / 1_000_000 + " ms");
        }
    }

    @Override
    public String toString() {
        return String.valueOf(mFile);
    }
}
