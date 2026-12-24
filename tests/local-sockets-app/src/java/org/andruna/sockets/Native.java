package org.andruna.sockets;

/** localsocket.c. A name that starts with {@code @} is abstract. */
final class Native {
    static {
        System.loadLibrary("localsocket");
    }

    static final int DGRAM = 2;
    static final int SEQPACKET = 5;

    private Native() {}

    /** Binds a socket, and listens; what failed, or null. */
    static native String serve(int type, String name);

    /** Says {@code text} to the socket, with the descriptor {@code fd}; what came of it. */
    static native String talk(int type, String name, String text, int fd);
}
