package org.andruna.server;

import android.os.Binder;
import android.os.ParcelFileDescriptor;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.util.Slog;

import java.io.FileDescriptor;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.List;
import java.util.function.Consumer;

/**
 * The system server's end of the broker channel to sysd (ADR 0073, ADR
 * 0074): one sequenced-packet socket, calls written by any Binder thread
 * (one writer at a time, so the parts of a message stay together), replies
 * matched to their call by sequence number on a reader thread, sysd's
 * notices (sequence 0) handed to a listener.
 *
 * <p>sysd duplicates the channel's pipe end into this process and names it
 * on the control channel ({@code broker <handle>}); the end is opened as
 * {@code /dev/andruna-handle/<handle>} (ADR 0089). File handles in replies
 * are opened the same way ({@link #adopt}).
 */
public final class Broker {
    private static final String TAG = "AndrunaBroker";
    /** The directory of handles sysd passed (andruna-lx handles.rs). */
    public static final String HANDLE_DIR = "/dev/andruna-handle/";
    /** How long a clipboard or document call may take. */
    public static final long CALL_TIMEOUT_MS = 15_000;
    /** Linux's {@code O_PATH} (not in {@code OsConstants}). */
    private static final int O_PATH = 010000000;

    private static final Object sLock = new Object();
    private static Broker sInstance;

    private final FileDescriptor mFd;
    private final Object mWriteLock = new Object();
    private final PendingCalls mPending = new PendingCalls();
    /** Notice listeners; each looks at the kinds it serves. */
    private final java.util.concurrent.CopyOnWriteArrayList<Consumer<BrokerCodec.Message>>
            mNotices = new java.util.concurrent.CopyOnWriteArrayList<>();

    /** Listeners of every channel, whenever it connects. */
    private static final java.util.concurrent.CopyOnWriteArrayList<Consumer<BrokerCodec.Message>>
            sStanding = new java.util.concurrent.CopyOnWriteArrayList<>();
    /** The last SCREEN_READER notice, which can come before its listener. */
    private static BrokerCodec.Message sScreenReader;

    private Broker(FileDescriptor fd) {
        mFd = fd;
    }

    /** Connects to the channel sysd passed as {@code handle}. */
    public static Broker connect(long handle) throws IOException {
        FileDescriptor fd = openHandle(handle, OsConstants.O_RDWR);
        Broker b = new Broker(fd);
        Thread t = new Thread(b::readLoop, "andruna-broker");
        t.setDaemon(true);
        t.start();
        synchronized (sLock) {
            Broker old = sInstance;
            sInstance = b;
            sLock.notifyAll();
            if (old != null) {
                old.close();
            }
        }
        Slog.i(TAG, "broker channel connected");
        return b;
    }

    /**
     * The channel; waits up to {@code waitMs} for sysd's control line.
     * Null when there is none (a system server without sysd's broker).
     */
    public static Broker get(long waitMs) {
        long end = System.currentTimeMillis() + waitMs;
        synchronized (sLock) {
            while (sInstance == null && System.currentTimeMillis() < end) {
                try {
                    sLock.wait(Math.max(1, end - System.currentTimeMillis()));
                } catch (InterruptedException e) {
                    break;
                }
            }
            return sInstance;
        }
    }

    /**
     * Opens a handle sysd duplicated into this process (ADR 0089). It is
     * this call's also when it fails: the handle is closed then.
     */
    static FileDescriptor openHandle(long handle, int flags) throws IOException {
        if (handle <= 0) {
            throw new IOException("no handle");
        }
        try {
            return Os.open(HANDLE_DIR + handle, flags | OsConstants.O_CLOEXEC, 0);
        } catch (ErrnoException e) {
            // ENXIO alone leaves the handle open (andruna-lx handles.rs,
            // `adopt`); after any other error its number may be another's.
            if (e.errno == OsConstants.ENXIO && (flags & O_PATH) == 0) {
                closeHandle(handle);
            }
            throw new IOException("cannot adopt handle " + handle + ": " + e.getMessage(), e);
        }
    }

    /**
     * Opens a pipe end that is a stream to the app it goes to (a Bluetooth
     * socket, ADR 0268), only to be passed on.
     */
    static FileDescriptor openStream(long handle) throws IOException {
        if (handle <= 0) {
            throw new IOException("no handle");
        }
        try {
            return Os.open(HANDLE_DIR + "stream-" + handle, O_PATH | OsConstants.O_CLOEXEC, 0);
        } catch (ErrnoException e) {
            throw new IOException("cannot hold handle " + handle + ": " + e.getMessage(), e);
        }
    }

    /** Closes a handle sysd duplicated into this process that nobody opened. */
    private static void closeHandle(long handle) {
        try {
            Os.close(Os.open(HANDLE_DIR + handle, O_PATH | OsConstants.O_CLOEXEC, 0));
        } catch (ErrnoException e) {
            Slog.w(TAG, "cannot close handle " + handle + ": " + e.getMessage());
        }
    }

    /**
     * A {@link ParcelFileDescriptor} for a file handle in a reply, with the
     * access of {@code mode} ({@code ParcelFileDescriptor.parseMode}'s
     * modes; sysd already opened, truncated or created the file).
     */
    public static ParcelFileDescriptor adopt(BrokerCodec.Message reply, String mode)
            throws IOException {
        int m = ParcelFileDescriptor.parseMode(mode);
        int acc = m & ParcelFileDescriptor.MODE_READ_WRITE;
        int flags = acc == ParcelFileDescriptor.MODE_READ_WRITE ? OsConstants.O_RDWR
                : acc == ParcelFileDescriptor.MODE_WRITE_ONLY ? OsConstants.O_WRONLY
                : OsConstants.O_RDONLY;
        if ((m & ParcelFileDescriptor.MODE_APPEND) != 0) {
            flags |= OsConstants.O_APPEND;
        }
        return new ParcelFileDescriptor(openHandle(reply.handle, flags));
    }

    /** Adds a listener of sysd's notices (each service its kinds). */
    public void addNoticeListener(Consumer<BrokerCodec.Message> l) {
        mNotices.addIfAbsent(l);
    }

    /**
     * Adds a listener of the notices of every channel, also one that is not
     * connected yet; it is told at once whether a screen reader runs.
     */
    static void addStandingListener(Consumer<BrokerCodec.Message> l) {
        BrokerCodec.Message last;
        synchronized (sStanding) {
            sStanding.add(l);
            last = sScreenReader;
        }
        if (last != null) {
            l.accept(last);
        }
    }

    private void notice(BrokerCodec.Message m) {
        List<Consumer<BrokerCodec.Message>> all;
        synchronized (sStanding) {
            if (m.kind == BrokerCodec.SCREEN_READER) {
                sScreenReader = m;
            }
            all = new java.util.ArrayList<>(sStanding);
        }
        all.addAll(mNotices);
        for (Consumer<BrokerCodec.Message> l : all) {
            try {
                l.accept(m);
            } catch (RuntimeException e) {
                Slog.w(TAG, "notice listener failed", e);
            }
        }
    }

    /** Sends {@code call}, a kind sysd does not answer. */
    void post(BrokerCodec.Message call) throws IOException {
        long seq = mPending.add();
        mPending.remove(seq);
        write(BrokerCodec.parts(call.kind, seq, BrokerCodec.body(call)));
    }

    /** The caller of the current Binder call, for a call to sysd. */
    public static BrokerCodec.Caller caller(Control control, String callingPackage) {
        int uid = Binder.getCallingUid();
        List<Control.Pkg> pkgs = control.packagesForUid(uid);
        if (callingPackage != null) {
            for (Control.Pkg p : pkgs) {
                if (p.name.equals(callingPackage)) {
                    return new BrokerCodec.Caller(uid, callingPackage, Binder.getCallingPid());
                }
            }
            // As Android's services: a package the caller does not run as.
            throw new SecurityException("uid " + uid + " is not " + callingPackage);
        }
        return new BrokerCodec.Caller(uid, callingPackage(control), Binder.getCallingPid());
    }

    /** The package of the current Binder call, also of a one-way one (which has no pid). */
    static String callingPackage(Control control) {
        int uid = Binder.getCallingUid();
        List<Control.Pkg> pkgs = control.packagesForUid(uid);
        if (pkgs.isEmpty()) {
            throw new SecurityException("uid " + uid + " has no package");
        }
        return pkgs.get(0).name;
    }

    /**
     * Sends {@code call} and waits for its reply ({@code timeoutMs} 0: no
     * limit, for pickers that wait for the user). An error reply is thrown
     * as its exception.
     */
    public BrokerCodec.Message call(BrokerCodec.Message call, long timeoutMs) throws IOException {
        long seq = mPending.add();
        try {
            write(BrokerCodec.parts(call.kind, seq, BrokerCodec.body(call)));
        } catch (IOException | RuntimeException e) {
            mPending.remove(seq);
            throw e;
        }
        BrokerCodec.Message r = mPending.await(seq, timeoutMs);
        if (r.kind == BrokerCodec.ERROR) {
            throw exception(r);
        }
        return r;
    }

    /** The exception of an error reply, as crates/andruna-ipc names it. */
    static IOException exception(BrokerCodec.Message r) {
        String m = r.errorMessage;
        switch (r.errorCode) {
            case BrokerCodec.E_DENIED:
                throw new SecurityException(m);
            case BrokerCodec.E_NOT_FOUND:
                return new FileNotFoundException(m);
            case BrokerCodec.E_INVALID:
                throw new IllegalArgumentException(m);
            case BrokerCodec.E_UNSUPPORTED:
                throw new UnsupportedOperationException(m);
            case BrokerCodec.E_NO_DIALOG_HOST:
                return new NoDialogHostException(m);
            case BrokerCodec.E_AGAIN:
                return new WhenReady.NotReadyException(m);
            default:
                return new IOException(m);
        }
    }

    /** No manager runs to show the picker. */
    public static final class NoDialogHostException extends IOException {
        NoDialogHostException(String m) {
            super(m);
        }
    }

    private void write(List<byte[]> parts) throws IOException {
        synchronized (mWriteLock) {
            for (byte[] p : parts) {
                try {
                    int n = Os.write(mFd, p, 0, p.length);
                    if (n != p.length) {
                        throw new IOException("short write on the broker channel");
                    }
                } catch (ErrnoException e) {
                    throw new IOException("broker channel: " + e.getMessage(), e);
                }
            }
        }
    }

    private void readLoop() {
        byte[] buf = new byte[BrokerCodec.PART_HEADER + BrokerCodec.PART_BODY + 4096];
        BrokerCodec.Assembler asm = new BrokerCodec.Assembler();
        while (true) {
            int n;
            try {
                n = Os.read(mFd, buf, 0, buf.length);
            } catch (ErrnoException | java.io.InterruptedIOException e) {
                if (e instanceof ErrnoException ee && ee.errno == OsConstants.EINTR) {
                    continue;
                }
                Slog.w(TAG, "broker channel read failed", e);
                break;
            }
            if (n <= 0) {
                break;
            }
            BrokerCodec.Message m;
            try {
                m = asm.push(buf, n);
            } catch (BrokerCodec.DecodeException e) {
                Slog.w(TAG, "bad broker message: " + e.getMessage());
                continue;
            }
            if (m == null) {
                continue;
            }
            if (m.seq == 0) {
                notice(m);
                continue;
            }
            if (!mPending.offer(m)) {
                Slog.w(TAG, "reply to no call (seq " + m.seq + ")");
                long handle = PendingCalls.handleIn(m);
                if (handle > 0) {
                    closeHandle(handle);
                }
            }
        }
        Slog.i(TAG, "broker channel closed");
        close();
    }

    private void close() {
        mPending.close();
    }
}
