package org.andruna.server;

import java.io.IOException;

/**
 * Asks sysd again for a file that it still makes ready: a copy of a long
 * video without the place it was taken takes longer than a call may (ADR
 * 0255). There is no limit here: sysd says when it gets nowhere.
 */
final class WhenReady {
    /** How long to wait before the next question; as {@code AGAIN_AFTER} in andruna-ipc. */
    static final long AGAIN_AFTER_MS = 100;

    /** sysd's answer that the file is not ready yet. */
    static final class NotReadyException extends IOException {
        NotReadyException(String m) {
            super(m);
        }
    }

    interface Question<T> {
        T ask() throws IOException;
    }

    interface Pause {
        void sleep(long ms);
    }

    private WhenReady() {}

    /** The answer to {@code q}, or its error, once there is one. */
    static <T> T ask(Question<T> q, Pause pause) throws IOException {
        while (true) {
            try {
                return q.ask();
            } catch (NotReadyException e) {
                pause.sleep(AGAIN_AFTER_MS);
            }
        }
    }
}
