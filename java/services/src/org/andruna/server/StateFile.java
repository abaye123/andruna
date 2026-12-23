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
 * renamed to {@code <name>.next.<n>}, a name no file has. From then on it is
 * the newest state and kept: the highest number is what a reader takes,
 * before the file itself. The {@link StateSettler} then renames it over the
 * file, which can wait 20 s where a virus scanner looks at it (ADR 0204).
 *
 * <p>A lower number is deleted before the highest one goes, so an old state
 * can neither be read again nor land on the file late: the rename of a
 * system server that still ends fails once its state is deleted.
 * crates/andruna-sysd/src/state_file.rs is the same for sysd, which also
 * reads {@code component-states.txt}.
 *
 * <p>What a service changed is in its memory at once and on disk soon after;
 * {@link #sync} is for what must not be lost once it was told.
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

    /** Between the file's name and the number of a state kept beside it. */
    private static final String NEXT = ".next.";
    /** How often a read is tried while states move. */
    private static final int READS = 5;

    private final File mFile;
    private final StateWriter mWriter;
    /** What was last written, to leave out a write that changes nothing; the writer's. */
    private byte[] mOnDisk;
    /** A replacement failed and that was told; the settler's. */
    private boolean mUnsettled;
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
     * The newest content, or null without a readable file. A file that
     * earlier versions left as {@code <name>.new} alone (they removed the
     * old file before the rename) is read too; its reader must refuse a cut
     * one.
     */
    byte[] read() {
        return read(true);
    }

    /**
     * As {@link #read}, for a reader that must not take a file it cannot
     * read now for none: null only when there is no file.
     */
    byte[] readOrFail() throws IOException {
        return newest(true);
    }

    /** The file's lines; null without a readable file. */
    String[] readLines() {
        byte[] b = read(false);
        return b != null ? new String(b, StandardCharsets.UTF_8).split("\r?\n", -1) : null;
    }

    private byte[] read(boolean orFresh) {
        try {
            return newest(orFresh);
        } catch (IOException e) {
            System.err.println(e.getMessage());
            return null;
        }
    }

    private byte[] newest(boolean orFresh) throws IOException {
        if (mFile == null) {
            return null;
        }
        for (int left = READS;; left--) {
            long[] kept = kept();
            File file = kept.length > 0 ? next(kept[kept.length - 1])
                    : orFresh && !mFile.exists() ? fresh() : mFile;
            try {
                byte[] b = Files.readAllBytes(file.toPath());
                if (kept.length > 0) {
                    // From an earlier run, or on its way already.
                    mWriter.settler().add(this);
                }
                return b;
            } catch (IOException e) {
                // A kept state can be in the file's place by now.
                if (kept.length == 0 && !file.exists() && kept().length == 0) {
                    return null;
                }
                if (left == 0) {
                    throw new IOException("cannot read " + file + ": " + e, e);
                }
            }
            try {
                Thread.sleep(left < READS - 1 ? ATTEMPT_MS : 0);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new IOException("cannot read " + file + ": interrupted", e);
            }
        }
    }

    /** The numbers of the states kept beside the file, the newest last. */
    private long[] kept() {
        String prefix = mFile.getName() + NEXT;
        String[] names = mFile.getAbsoluteFile().getParentFile().list(
                (dir, name) -> name.startsWith(prefix)
                        && name.substring(prefix.length()).matches("[1-9][0-9]{0,17}"));
        return names == null ? new long[0] : Arrays.stream(names)
                .mapToLong(n -> Long.parseLong(n.substring(prefix.length()))).sorted().toArray();
    }

    private File next(long n) {
        return new File(mFile.getPath() + NEXT + n);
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

    /** On the writer's thread; false when the content could not be kept. */
    boolean keep(Content content) {
        try {
            byte[] b = content.get();
            if (Arrays.equals(b, mOnDisk)) {
                mError = null;
                return true;
            }
            for (int left = ATTEMPTS - 1;; left--) {
                try {
                    keep(b);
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

    private void keep(byte[] b) throws IOException {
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
        long[] kept = kept();
        long n = kept.length > 0 ? kept[kept.length - 1] + 1 : 1;
        Files.move(tmp.toPath(), next(n).toPath(), StandardCopyOption.ATOMIC_MOVE);
        mWriter.settler().add(this);
        long end = System.nanoTime();
        if (end - start > SLOW_NS) {
            System.err.println("slow disk: " + mFile + " create and write "
                    + (written - start) / 1_000_000 + " ms, sync "
                    + (synced - written) / 1_000_000 + " ms, close "
                    + (closed - synced) / 1_000_000 + " ms, rename "
                    + (end - closed) / 1_000_000 + " ms");
        }
    }

    /**
     * On the settler's thread: the file gets the newest state kept beside
     * it. False when that has to be tried again.
     */
    boolean settle() {
        long[] kept = kept();
        if (kept.length == 0) {
            return true;
        }
        File newest = next(kept[kept.length - 1]);
        long start = System.nanoTime();
        try {
            for (int i = 0; i < kept.length - 1; i++) {
                Files.deleteIfExists(next(kept[i]).toPath());
            }
            // rename(2): the old file is there until the new one is.
            Files.move(newest.toPath(), mFile.toPath(), StandardCopyOption.ATOMIC_MOVE,
                    StandardCopyOption.REPLACE_EXISTING);
        } catch (IOException | RuntimeException e) {
            // Nothing is lost: readers take the newest one kept.
            if (newest.exists() && !mUnsettled) {
                mUnsettled = true;
                System.err.println("cannot replace " + mFile + " (tried again): " + e);
            }
            return false;
        }
        mUnsettled = false;
        long ms = (System.nanoTime() - start) / 1_000_000;
        if (ms * 1_000_000 > SLOW_NS) {
            System.err.println("slow disk: " + mFile + " replaced in " + ms + " ms");
        }
        return true;
    }

    @Override
    public String toString() {
        return String.valueOf(mFile);
    }
}
