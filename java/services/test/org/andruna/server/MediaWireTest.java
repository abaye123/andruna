package org.andruna.server;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/** {@link MediaWire} against andruna-ipc's golden bytes. */
public final class MediaWireTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) throws Exception {
        Map<String, byte[]> g = new HashMap<>();
        for (String l : Files.readAllLines(Path.of(args[0]))) {
            if (!l.startsWith("#") && !l.isBlank()) {
                String[] w = l.split(" ");
                g.put(w[0], HexFormat.of().parseHex(w[1]));
            }
        }
        check(Arrays.equals(g.get("request.access"), MediaWire.access()), "request.access");
        check(Arrays.equals(g.get("request.sync"),
                MediaWire.sync(0xF102_0304_0506_0708L, 300)), "request.sync");
        check(Arrays.equals(g.get("request.move"),
                MediaWire.move("DCIM/Camera/a.jpg", "Pictures/\u05d3.jpg")), "request.move");
        check(Arrays.equals(g.get("request.ask"), MediaWire.ask(MediaWire.ACTION_DELETE,
                List.of("Andruna/Camera/DCIM/a.jpg", "Andruna/B/Music/b.mp3"))), "request.ask");
        MediaWire.Response r = MediaWire.decode(g.get("response.access"));
        check(r.kind == MediaWire.ACCESS && r.access
                == (MediaWire.IMAGES | MediaWire.VIDEO | MediaWire.WRITE), "response.access");
        r = MediaWire.decode(g.get("response.items"));
        check(r.kind == MediaWire.ITEMS && r.session == 0xF102_0304_0506_0708L && r.upto == 301
                && r.more && r.reset && r.items.size() == 2, "response.items");
        MediaWire.Item a = r.items.get(0);
        check(a.folder.equals("Camera") && a.path.equals("DCIM/Camera/a.jpg")
                && a.owner.equals("org.example.camera") && a.ownerUid == 10_007 && a.kind == 1
                && a.mimeType.equals("image/jpeg") && a.size == 5_000_000_000L
                && a.modifiedMs == 1_790_000_000_123L && a.width == 4000 && a.height == 3000
                && a.orientation == 270 && a.durationMs == 0 && a.takenMs == -1000, "a picture");
        MediaWire.Item b = r.items.get(1);
        check(b.owner.isEmpty() && b.kind == 2 && b.durationMs == 61_000
                && b.title.equals("\u05e9\u05d9\u05e8") && b.artist.equals("A")
                && b.album.equals("L"), "a song");
        check(a.same(a) && !a.same(b) && !a.same(null), "the same file");
        check(r.removed.size() == 1 && r.removed.get(0)[0].equals("Camera")
                && r.removed.get(0)[1].equals("DCIM/old.jpg"), "a file that is gone");
        check(MediaWire.decode(g.get("response.done")).kind == MediaWire.DONE, "response.done");
        check(MediaWire.decode(g.get("response.answer")).answer, "response.answer");
        // A part of a message is none, wherever it ends.
        byte[] all = g.get("response.items");
        for (int n = 0; n < all.length; n++) {
            try {
                MediaWire.decode(Arrays.copyOf(all, n));
                throw new AssertionError("decoded " + n + " bytes");
            } catch (MediaWire.DecodeException e) {
                // As it should.
            }
        }
        System.out.println("MediaWireTest: ok");
    }
}
