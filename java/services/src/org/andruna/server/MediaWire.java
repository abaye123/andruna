package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The media store's requests to sysd (crates/andruna-ipc/src/media.rs, ADR
 * 0255, ADR 0256), carried in {@link BrokerCodec#MEDIA} calls. Plain Java
 * with no framework types, so the host tests check it against the Rust
 * golden file (crates/andruna-ipc/tests/golden/v1-media-broker.txt).
 */
final class MediaWire {
    // What an app may do with other apps' files (andruna_ipc::media::access).
    static final int IMAGES = 1;
    static final int VIDEO = 2;
    static final int AUDIO = 4;
    static final int OTHER = 8;
    static final int WRITE = 16;

    // Actions (andruna_ipc::media::MediaAction).
    static final int ACTION_WRITE = 0;
    static final int ACTION_TRASH = 1;
    static final int ACTION_UNTRASH = 2;
    static final int ACTION_FAVORITE = 3;
    static final int ACTION_UNFAVORITE = 4;
    static final int ACTION_DELETE = 5;

    // Responses.
    static final int ACCESS = 0x81;
    static final int ITEMS = 0x82;
    static final int DONE = 0x83;
    static final int ANSWER = 0x84;

    private MediaWire() {
    }

    /** A response that cannot be read. */
    static final class DecodeException extends Exception {
        DecodeException(String m) {
            super(m);
        }
    }

    /** One file of the apps' folders. */
    static final class Item {
        String folder = "";
        /** In that app's shared storage: {@code DCIM/Camera/a.jpg}. */
        String path = "";
        /** The installed app whose folder it is, or "". */
        String owner = "";
        int ownerUid;
        /** MediaStore's MEDIA_TYPE. */
        int kind;
        String mimeType = "";
        long size;
        long modifiedMs;
        int width;
        int height;
        int orientation;
        long durationMs;
        long takenMs;
        String title = "";
        String artist = "";
        String album = "";

        /** Whether the file is as {@code o} says, apart from its owner. */
        boolean same(Item o) {
            return o != null && kind == o.kind && size == o.size && modifiedMs == o.modifiedMs
                    && width == o.width && height == o.height && orientation == o.orientation
                    && durationMs == o.durationMs && takenMs == o.takenMs
                    && title.equals(o.title) && artist.equals(o.artist)
                    && album.equals(o.album);
        }
    }

    /** A decoded response: {@link #kind} says which fields are set. */
    static final class Response {
        int kind;
        int access;
        long session;
        long upto;
        boolean more;
        boolean reset;
        List<Item> items;
        /** {folder, path}. */
        List<String[]> removed;
        boolean answer;
    }

    static byte[] access() {
        return new byte[] {1};
    }

    static byte[] sync(long session, long after) {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        b.write(2);
        number(b, session, 8);
        number(b, after, 8);
        return b.toByteArray();
    }

    static byte[] move(String from, String to) {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        b.write(3);
        text(b, from);
        text(b, to);
        return b.toByteArray();
    }

    static byte[] ask(int action, List<String> paths) {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        b.write(4);
        b.write(action);
        number(b, paths.size(), 4);
        for (String p : paths) {
            text(b, p);
        }
        return b.toByteArray();
    }

    private static void number(ByteArrayOutputStream out, long v, int bytes) {
        for (int i = 0; i < bytes; i++) {
            out.write((int) (v >>> (8 * i)));
        }
    }

    private static void text(ByteArrayOutputStream out, String s) {
        byte[] b = s.getBytes(StandardCharsets.UTF_8);
        number(out, b.length, 4);
        out.write(b, 0, b.length);
    }

    private static final class R {
        final byte[] b;
        int pos;

        R(byte[] b) {
            this.b = b;
        }

        long number(int bytes) throws DecodeException {
            if (b.length - pos < bytes) {
                throw new DecodeException("truncated");
            }
            long v = 0;
            for (int i = 0; i < bytes; i++) {
                v |= (b[pos++] & 0xFFL) << (8 * i);
            }
            return v;
        }

        boolean bool() throws DecodeException {
            long v = number(1);
            if (v > 1) {
                throw new DecodeException("bad boolean");
            }
            return v == 1;
        }

        String text() throws DecodeException {
            long n = number(4);
            if (n > b.length - pos) {
                throw new DecodeException("truncated");
            }
            String s = new String(b, pos, (int) n, StandardCharsets.UTF_8);
            pos += (int) n;
            return s;
        }

        /** The count of a list whose entries have {@code least} bytes or more. */
        int count(int least) throws DecodeException {
            long n = number(4);
            if (n > (b.length - pos) / least) {
                throw new DecodeException("truncated");
            }
            return (int) n;
        }
    }

    static Response decode(byte[] bytes) throws DecodeException {
        R r = new R(bytes);
        Response out = new Response();
        out.kind = (int) r.number(1);
        switch (out.kind) {
            case ACCESS:
                out.access = (int) r.number(4);
                break;
            case ITEMS: {
                out.session = r.number(8);
                out.upto = r.number(8);
                out.more = r.bool();
                out.reset = r.bool();
                int n = r.count(77);
                out.items = new ArrayList<>(n);
                for (int i = 0; i < n; i++) {
                    out.items.add(item(r));
                }
                int gone = r.count(8);
                out.removed = new ArrayList<>(gone);
                for (int i = 0; i < gone; i++) {
                    out.removed.add(new String[] {r.text(), r.text()});
                }
                break;
            }
            case DONE:
                break;
            case ANSWER:
                out.answer = r.bool();
                break;
            default:
                throw new DecodeException("unknown response " + out.kind);
        }
        if (r.pos != bytes.length) {
            throw new DecodeException("trailing bytes");
        }
        return out;
    }

    private static Item item(R r) throws DecodeException {
        Item i = new Item();
        i.folder = r.text();
        i.path = r.text();
        i.owner = r.text();
        i.ownerUid = (int) r.number(4);
        i.kind = (int) r.number(1);
        i.mimeType = r.text();
        i.size = r.number(8);
        i.modifiedMs = r.number(8);
        i.width = (int) r.number(4);
        i.height = (int) r.number(4);
        i.orientation = (int) r.number(4);
        i.durationMs = r.number(8);
        i.takenMs = r.number(8);
        i.title = r.text();
        i.artist = r.text();
        i.album = r.text();
        return i;
    }
}
