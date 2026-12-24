package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.StandardCharsets;
import java.util.List;

/**
 * The accessibility tree of apps' windows between the {@code accessibility}
 * service and the processes that own the windows
 * (crates/andruna-ipc/src/accessibility.rs, ADR 0269): requests come in
 * {@link BrokerCodec#ACCESSIBILITY} notices, updates go in
 * {@link BrokerCodec#ACCESSIBILITY_UPDATE}. Plain Java with no framework
 * types, so the host tests check it against the Rust golden file
 * (crates/andruna-ipc/tests/golden/v1-accessibility.txt).
 */
final class AccessibilityWire {
    // Requests.
    static final int LISTEN = 1;
    static final int WINDOWS = 2;
    static final int NODES = 3;
    static final int FOCUS = 4;
    static final int ACT = 5;

    // Actions.
    static final int CLICK = 1;
    static final int ACTION_FOCUS = 2;
    static final int SCROLL_FORWARD = 3;
    static final int SCROLL_BACKWARD = 4;
    static final int SCROLL_UP = 5;
    static final int SCROLL_DOWN = 6;
    static final int SCROLL_LEFT = 7;
    static final int SCROLL_RIGHT = 8;
    static final int EXPAND = 9;
    static final int COLLAPSE = 10;
    static final int SELECT = 11;
    static final int SHOW_ON_SCREEN = 12;
    static final int SET_TEXT = 13;
    static final int SET_SELECTION = 14;
    static final int SET_PROGRESS = 15;

    // Events.
    static final int FOCUSED = 1;
    static final int CONTENT = 2;
    static final int TEXT = 3;
    static final int SELECTION = 4;
    static final int SCROLLED = 5;
    static final int SELECTED = 6;
    static final int WINDOWS_CHANGED = 7;
    static final int ANNOUNCEMENT = 8;
    static final int CLICKED = 9;

    // Node flags.
    static final int CHECKABLE = 1;
    static final int FOCUSABLE = 1 << 1;
    static final int IS_FOCUSED = 1 << 2;
    static final int IS_SELECTED = 1 << 3;
    static final int CLICKABLE = 1 << 4;
    static final int LONG_CLICKABLE = 1 << 5;
    static final int ENABLED = 1 << 6;
    static final int PASSWORD = 1 << 7;
    static final int SCROLLABLE = 1 << 8;
    static final int VISIBLE = 1 << 9;
    static final int EDITABLE = 1 << 10;
    static final int OPENS_POPUP = 1 << 11;
    static final int MULTI_LINE = 1 << 12;
    static final int CONTENT_INVALID = 1 << 13;
    static final int SCREEN_READER_FOCUSABLE = 1 << 14;
    static final int SHOWING_HINT = 1 << 15;
    static final int HEADING = 1 << 16;
    static final int TEXT_SELECTABLE = 1 << 17;
    static final int REQUIRED = 1 << 18;
    static final int DISMISSABLE = 1 << 19;

    /** The most characters of a node's text; of its other strings a half. */
    static final int MAX_TEXT = 8192;
    static final int MAX_STRING = 4096;
    /** The most children of a node that are told. */
    static final int MAX_CHILDREN = 1000;
    /** The most nodes in one update. */
    static final int MAX_NODES = 64;
    static final int MAX_WINDOWS = 64;
    /** Nodes are added to an update while it is shorter than this. */
    static final int NODES_BUDGET = 256 * 1024;
    /** The longest text to set, in UTF-8 bytes. */
    private static final int MAX_SET_TEXT = 64 * 1024;

    private AccessibilityWire() {
    }

    /** A request that cannot be read. */
    static final class DecodeException extends Exception {
        DecodeException(String m) {
            super(m);
        }
    }

    /** A decoded request: {@link #op} says which fields are set. */
    static final class Request {
        int op;
        boolean on;
        int seq;
        int window;
        long node;
        int action;
        String text;
        int start;
        int end;
        float value;
    }

    static final class Window {
        int id;
        CharSequence title;
        int left;
        int top;
        int right;
        int bottom;
        boolean main;
        boolean modal;
        boolean focused;
    }

    /** What an AccessibilityNodeInfo says; strings may be null. */
    static final class Node {
        long id;
        long parent;
        long[] children = new long[0];
        int left;
        int top;
        int right;
        int bottom;
        int flags;
        int actions;
        int checked;
        int expanded;
        int live;
        CharSequence className;
        CharSequence text;
        CharSequence description;
        CharSequence state;
        CharSequence hint;
        CharSequence error;
        CharSequence paneTitle;
        CharSequence tooltip;
        CharSequence viewId;
        CharSequence role;
        long labeledBy;
        int selectionStart = -1;
        int selectionEnd = -1;
        /** Least, most and current; or null. */
        float[] range;
        /** Rows and columns, -1 when not known; or null. */
        int[] collection;
        /** Row, row span, column and column span; or null. */
        int[] item;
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

        int i32() throws DecodeException {
            return u8() | (u8() << 8) | (u8() << 16) | (u8() << 24);
        }

        long i64() throws DecodeException {
            return (i32() & 0xFFFFFFFFL) | ((long) i32() << 32);
        }

        boolean bool() throws DecodeException {
            int v = u8();
            if (v > 1) {
                throw new DecodeException("not a bool");
            }
            return v == 1;
        }

        String str(int max) throws DecodeException {
            int n = i32();
            if (n < 0 || n > max || n > b.length - pos) {
                throw new DecodeException("truncated");
            }
            try {
                String s = StandardCharsets.UTF_8.newDecoder()
                        .decode(ByteBuffer.wrap(b, pos, n)).toString();
                pos += n;
                return s;
            } catch (CharacterCodingException e) {
                throw new DecodeException("not UTF-8");
            }
        }
    }

    static Request decode(byte[] b) throws DecodeException {
        R r = new R(b);
        Request q = new Request();
        q.op = r.u8();
        switch (q.op) {
            case LISTEN -> q.on = r.bool();
            case WINDOWS, FOCUS -> q.seq = r.i32();
            case NODES -> {
                q.seq = r.i32();
                q.window = r.i32();
                q.node = r.i64();
            }
            case ACT -> {
                q.seq = r.i32();
                q.window = r.i32();
                q.node = r.i64();
                q.action = r.u8();
                switch (q.action) {
                    case SET_TEXT -> q.text = r.str(MAX_SET_TEXT);
                    case SET_SELECTION -> {
                        q.start = r.i32();
                        q.end = r.i32();
                    }
                    case SET_PROGRESS -> q.value = Float.intBitsToFloat(r.i32());
                    default -> {
                        if (q.action < CLICK || q.action > SHOW_ON_SCREEN) {
                            throw new DecodeException("unknown action " + q.action);
                        }
                    }
                }
            }
            default -> throw new DecodeException("unknown request " + q.op);
        }
        if (r.pos != b.length) {
            throw new DecodeException("trailing bytes");
        }
        return q;
    }

    private static final class W extends ByteArrayOutputStream {
        W(int op) {
            write(op);
        }

        W u8(int v) {
            write(v);
            return this;
        }

        W bool(boolean v) {
            return u8(v ? 1 : 0);
        }

        W i32(int v) {
            for (int i = 0; i < 4; i++) {
                write(v >> (8 * i));
            }
            return this;
        }

        W i64(long v) {
            return i32((int) v).i32((int) (v >> 32));
        }

        /** The first {@code max} characters of {@code s}; null is empty. */
        W str(CharSequence s, int max) {
            // An unpaired surrogate becomes "?": as long, so ranges stay right.
            byte[] b = s == null ? new byte[0] : cut(s, max).getBytes(StandardCharsets.UTF_8);
            i32(b.length);
            write(b, 0, b.length);
            return this;
        }

        void node(Node n) {
            i64(n.id).i64(n.parent);
            int children = Math.min(n.children.length, MAX_CHILDREN);
            i32(children);
            for (int i = 0; i < children; i++) {
                i64(n.children[i]);
            }
            i32(n.left).i32(n.top).i32(n.right).i32(n.bottom).i32(n.flags).i32(n.actions);
            u8(n.checked).u8(n.expanded).u8(n.live);
            str(n.className, 256).str(n.text, MAX_TEXT);
            for (CharSequence s : new CharSequence[] {n.description, n.state, n.hint, n.error,
                    n.paneTitle, n.tooltip, n.viewId, n.role}) {
                str(s, MAX_STRING);
            }
            i64(n.labeledBy).i32(n.selectionStart).i32(n.selectionEnd);
            bool(n.range != null);
            if (n.range != null) {
                for (float v : n.range) {
                    i32(Float.floatToIntBits(v));
                }
            }
            for (int[] list : new int[][] {n.collection, n.item}) {
                bool(list != null);
                if (list != null) {
                    for (int v : list) {
                        i32(v);
                    }
                }
            }
        }
    }

    /** The first {@code max} characters, no half of a pair at the end. */
    static String cut(CharSequence s, int max) {
        int n = s.length();
        if (n > max) {
            n = Character.isHighSurrogate(s.charAt(max - 1)) ? max - 1 : max;
        }
        return s.subSequence(0, n).toString();
    }

    static byte[] windows(int seq, List<Window> windows) {
        int n = Math.min(windows.size(), MAX_WINDOWS);
        W w = new W(0x81).i32(seq).i32(n);
        for (Window x : windows.subList(0, n)) {
            w.i32(x.id).str(x.title, MAX_STRING);
            w.i32(x.left).i32(x.top).i32(x.right).i32(x.bottom);
            w.bool(x.main).bool(x.modal).bool(x.focused);
        }
        return w.toByteArray();
    }

    /** The first node is always told; further ones while they fit. */
    static byte[] nodes(int seq, int window, List<Node> nodes) {
        return nodes(0x82, seq, window, nodes);
    }

    static byte[] focus(int seq, int window, List<Node> nodes) {
        return nodes(0x83, seq, window, nodes);
    }

    private static byte[] nodes(int op, int seq, int window, List<Node> nodes) {
        W body = new W(op).i32(seq).i32(window);
        W list = new W(0);
        int n = 0;
        for (Node x : nodes) {
            if (n == MAX_NODES || list.size() > NODES_BUDGET) {
                break;
            }
            list.node(x);
            n++;
        }
        body.i32(n);
        byte[] b = list.toByteArray();
        body.write(b, 1, b.length - 1);
        return body.toByteArray();
    }

    static byte[] acted(int seq, boolean done) {
        return new W(0x84).i32(seq).bool(done).toByteArray();
    }

    static byte[] event(int kind, int window, long node, CharSequence text) {
        return new W(0x85).u8(kind).i32(window).i64(node).str(text, MAX_STRING).toByteArray();
    }
}
