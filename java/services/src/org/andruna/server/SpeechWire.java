package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The text to speech service's requests to sysd
 * (crates/andruna-ipc/src/speech.rs, ADR 0239), carried in
 * {@link BrokerCodec#SPEECH} calls. Plain Java with no framework types, so
 * the host tests check it against the Rust golden file
 * (crates/andruna-ipc/tests/golden/v1-speech-broker.txt). The frames of the
 * speech itself are read by the engine in the app's process
 * (android.speech.tts.AndrunaSpeechService, patches/frameworks/base/0013).
 */
final class SpeechWire {
    // Requests.
    private static final int LIST = 1;
    private static final int SPEAK = 2;
    // Responses.
    static final int VOICES = 0x81;
    static final int SPEAKING = 0x82;
    static final int NO_VOICE = 0x83;
    static final int BUSY = 0x84;
    static final int UNAVAILABLE = 0x85;

    private SpeechWire() {
    }

    /** A response that cannot be read. */
    static final class DecodeException extends Exception {
        DecodeException(String m) {
            super(m);
        }
    }

    /** A voice installed in Windows. */
    static final class Voice {
        final String id;
        final String name;
        /** BCP 47. */
        final String language;

        Voice(String id, String name, String language) {
            this.id = id;
            this.name = name;
            this.language = language;
        }
    }

    /** A decoded response: {@link #kind} says which fields are set. */
    static final class Response {
        int kind;
        /** The id of Windows' default voice; empty when there is none. */
        String defaultVoice;
        List<Voice> voices;
        long handle;
    }

    static byte[] voices() {
        return new byte[] {LIST};
    }

    /** Speaks {@code text}; the rate and the pitch are percent of the normal ones. */
    static byte[] speak(String voiceId, String text, int rate, int pitch) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        out.write(SPEAK);
        str(out, voiceId);
        str(out, text);
        u32(out, rate);
        u32(out, pitch);
        return out.toByteArray();
    }

    private static void u32(ByteArrayOutputStream out, int v) {
        for (int i = 0; i < 4; i++) {
            out.write(v >> (8 * i));
        }
    }

    private static void str(ByteArrayOutputStream out, String s) {
        // An unpaired surrogate becomes "?": as long, so ranges stay right.
        byte[] b = s.getBytes(StandardCharsets.UTF_8);
        u32(out, b.length);
        out.write(b, 0, b.length);
    }

    private static final class R {
        final byte[] b;
        int pos;

        R(byte[] b) {
            this.b = b;
        }

        int u8() throws DecodeException {
            if (pos >= b.length) {
                throw new DecodeException("truncated");
            }
            return b[pos++] & 0xFF;
        }

        long u32() throws DecodeException {
            return u8() | (u8() << 8) | (u8() << 16) | ((long) u8() << 24);
        }

        String str() throws DecodeException {
            long n = u32();
            if (b.length - pos < n) {
                throw new DecodeException("truncated");
            }
            String s = new String(b, pos, (int) n, StandardCharsets.UTF_8);
            pos += (int) n;
            return s;
        }
    }

    static Response decodeResponse(byte[] b) throws DecodeException {
        R r = new R(b);
        Response p = new Response();
        p.kind = r.u8();
        switch (p.kind) {
            case VOICES -> {
                p.defaultVoice = r.str();
                long n = r.u32();
                // Each voice is three strings, 12 bytes at least.
                if (n > (b.length - r.pos) / 12) {
                    throw new DecodeException("truncated");
                }
                p.voices = new ArrayList<>();
                for (int i = 0; i < n; i++) {
                    p.voices.add(new Voice(r.str(), r.str(), r.str()));
                }
            }
            case SPEAKING -> p.handle = r.u32() | (r.u32() << 32);
            case NO_VOICE, BUSY, UNAVAILABLE -> { }
            default -> throw new DecodeException("unknown response " + p.kind);
        }
        if (r.pos != b.length) {
            throw new DecodeException("trailing bytes");
        }
        return p;
    }
}
