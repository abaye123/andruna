package org.andruna.server;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/**
 * Host test of {@link AccessibilityWire} against andruna-ipc's golden bytes
 * (crates/andruna-ipc/tests/golden/v1-accessibility.txt): the requests
 * decode with the fields Rust put in, and the updates Java writes are the
 * bytes Rust wrote. Run by {@code python java/services/build.py --test};
 * exits 1 on a failure.
 */
public final class AccessibilityWireTest {
    private static final long NODE = 0x0000_0007_0000_0003L;
    private static final long ROOT = (-1L << 32) | 0x7FFFFFFE;
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    private static void refused(byte[] b, String what) {
        try {
            AccessibilityWire.decode(b);
            check(false, what);
        } catch (AccessibilityWire.DecodeException expected) {
            // Refused.
        }
    }

    private static AccessibilityWire.Node fullNode() {
        AccessibilityWire.Node n = new AccessibilityWire.Node();
        n.id = NODE;
        n.parent = ROOT;
        n.children = new long[] {9, -10};
        n.left = -1;
        n.top = 2;
        n.right = 300;
        n.bottom = 400;
        n.flags = AccessibilityWire.CHECKABLE | AccessibilityWire.ENABLED
                | AccessibilityWire.DISMISSABLE;
        n.actions = 1 | 1 << 15;
        n.checked = 2;
        n.expanded = 1;
        n.live = 1;
        n.className = "android.widget.CheckBox";
        n.text = "שלום";
        n.description = "d";
        n.state = "s";
        n.hint = "h";
        n.error = "e";
        n.paneTitle = "p";
        n.tooltip = "t";
        n.viewId = "a:id/b";
        n.role = "r";
        n.labeledBy = 11;
        n.selectionStart = 1;
        n.selectionEnd = 4;
        n.range = new float[] {0, 10, 2.5f};
        n.collection = new int[] {3, -1};
        n.item = new int[] {1, 2, 3, 4};
        return n;
    }

    public static void main(String[] args) throws Exception {
        HexFormat hex = HexFormat.of();
        Map<String, byte[]> g = new HashMap<>();
        for (String line : Files.readAllLines(Path.of(args[0]), StandardCharsets.UTF_8)) {
            if (line.isBlank() || line.startsWith("#")) {
                continue;
            }
            String[] w = line.trim().split(" ");
            g.put(w[0], hex.parseHex(w[1]));
        }
        AccessibilityWire.Request q = AccessibilityWire.decode(g.get("request.listen"));
        check(q.op == AccessibilityWire.LISTEN && q.on, "request.listen");
        q = AccessibilityWire.decode(g.get("request.windows"));
        check(q.op == AccessibilityWire.WINDOWS && q.seq == 1, "request.windows");
        q = AccessibilityWire.decode(g.get("request.nodes"));
        check(q.op == AccessibilityWire.NODES && q.seq == 2 && q.window == 3 && q.node == ROOT,
                "request.nodes");
        q = AccessibilityWire.decode(g.get("request.focus"));
        check(q.op == AccessibilityWire.FOCUS && q.seq == 4, "request.focus");
        q = AccessibilityWire.decode(g.get("request.click"));
        check(q.op == AccessibilityWire.ACT && q.seq == 5 && q.window == 3 && q.node == NODE
                && q.action == AccessibilityWire.CLICK, "request.click");
        q = AccessibilityWire.decode(g.get("request.set_text"));
        check(q.action == AccessibilityWire.SET_TEXT && q.text.equals("שלום"),
                "request.set_text");
        q = AccessibilityWire.decode(g.get("request.set_selection"));
        check(q.action == AccessibilityWire.SET_SELECTION && q.start == 1 && q.end == 4,
                "request.set_selection");
        q = AccessibilityWire.decode(g.get("request.set_progress"));
        check(q.action == AccessibilityWire.SET_PROGRESS && q.value == 2.5f,
                "request.set_progress");

        AccessibilityWire.Window w = new AccessibilityWire.Window();
        w.id = 3;
        w.title = "Notes";
        w.right = 400;
        w.bottom = 800;
        w.main = true;
        w.focused = true;
        check(Arrays.equals(g.get("update.windows"), AccessibilityWire.windows(1, List.of(w))),
                "update.windows");
        AccessibilityWire.Node small = new AccessibilityWire.Node();
        small.id = 9;
        check(Arrays.equals(g.get("update.nodes"),
                AccessibilityWire.nodes(2, 3, List.of(fullNode(), small))), "update.nodes");
        check(Arrays.equals(g.get("update.no_focus"), AccessibilityWire.focus(4, -1, List.of())),
                "update.no_focus");
        check(Arrays.equals(g.get("update.acted"), AccessibilityWire.acted(5, true)),
                "update.acted");
        check(Arrays.equals(g.get("update.event"),
                AccessibilityWire.event(AccessibilityWire.ANNOUNCEMENT, 3, 9, "Saved")),
                "update.event");

        refused(new byte[0], "nothing");
        refused(new byte[] {9}, "an unknown request");
        refused(new byte[] {1, 2}, "a bool of 2");
        refused(new byte[] {1, 1, 0}, "trailing bytes");
        byte[] text = g.get("request.set_text").clone();
        refused(Arrays.copyOf(text, text.length - 1), "a cut text");
        text[text.length - 1] = 0;
        refused(text, "not UTF-8");
        byte[] action = g.get("request.click").clone();
        action[action.length - 1] = 16;
        refused(action, "an unknown action");

        // The limits: no half of a pair, few nodes, few bytes.
        check(AccessibilityWire.cut("ab😀", 3).equals("ab"), "a pair is not cut");
        check(AccessibilityWire.cut("ab😀", 4).equals("ab😀"), "a pair that fits");
        List<AccessibilityWire.Node> many = new ArrayList<>();
        for (int i = 0; i < 200; i++) {
            AccessibilityWire.Node n = new AccessibilityWire.Node();
            n.text = "ש".repeat(100_000);
            n.children = new long[5000];
            many.add(n);
        }
        byte[] b = AccessibilityWire.nodes(1, 1, many);
        check(b.length < 300 * 1024, "a hostile tree is " + b.length + " bytes");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("AccessibilityWireTest passed (" + g.size() + " golden messages)");
    }
}
