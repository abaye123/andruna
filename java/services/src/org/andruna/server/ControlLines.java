package org.andruna.server;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.function.Consumer;
import java.util.function.Predicate;

/**
 * Reads sysd's control lines and applies them one after the other, in
 * order: launches, window changes and resets all wait for the line before
 * them. So nothing a line does may wait for the disk; what it changes in a
 * file goes to the {@link StateWriter}. Plain Java, so the host tests run
 * it ({@code SlowDiskTest}).
 */
final class ControlLines {
    private ControlLines() {}

    /**
     * Applies the lines of {@code in} until it ends. {@code refused} gets
     * the first word of a line {@code apply} does not accept: the rest may
     * hold a link with a sign-in code.
     */
    static void read(InputStream in, Predicate<String> apply, Consumer<String> refused)
            throws IOException {
        try (BufferedReader r = new BufferedReader(
                new InputStreamReader(in, StandardCharsets.UTF_8))) {
            String line;
            while ((line = r.readLine()) != null) {
                if (!line.isEmpty() && !apply.test(line)) {
                    refused.accept(line.trim().split(" ", 2)[0]);
                }
            }
        }
    }
}
