package com.google.clearsilver.jsilver;

import com.google.clearsilver.jsilver.data.Data;
import com.google.clearsilver.jsilver.resourceloader.ClassLoaderResourceLoader;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Build tool only: the part of the JSilver template engine that AppSearch's
 * safeparcel annotation processor uses, so that the processor runs from its
 * sources without the library. Tags: var, if, else, each, with paths
 * ({@code a.b}) and {@code ==} between them.
 */
public final class JSilver {
    private static final Pattern TAG = Pattern.compile("<\\?cs\\s+(.*?)\\s*\\?>", Pattern.DOTALL);

    private final ClassLoaderResourceLoader mLoader;

    public JSilver(ClassLoaderResourceLoader loader, JSilverOptions options) {
        mLoader = loader;
    }

    public Data createData() {
        return new Data();
    }

    /** A piece of text, or a tag with its body and the body of its else. */
    private static final class Node {
        final String tag;
        final List<Node> body = new ArrayList<>();
        final List<Node> otherwise = new ArrayList<>();
        boolean inElse;

        Node(String tag) {
            this.tag = tag;
        }

        void add(Node n) {
            (inElse ? otherwise : body).add(n);
        }
    }

    public void render(String name, Data data, Appendable out) throws IOException {
        render(parse(mLoader.load(name)).body, data, new HashMap<>(), out);
    }

    private static Node parse(String text) {
        List<Node> stack = new ArrayList<>(List.of(new Node("")));
        Matcher m = TAG.matcher(text);
        int at = 0;
        while (m.find()) {
            Node top = stack.get(stack.size() - 1);
            top.add(new Node("text:" + text.substring(at, m.start())));
            at = m.end();
            String tag = m.group(1);
            if (tag.equals("/if") || tag.equals("/each")) {
                if (!top.tag.startsWith(tag.substring(1) + ":")) {
                    throw new IllegalStateException(tag + " closes " + top.tag);
                }
                stack.remove(stack.size() - 1);
            } else if (tag.equals("else")) {
                top.inElse = true;
            } else if (tag.startsWith("var:")) {
                top.add(new Node(tag));
            } else if (tag.startsWith("if:") || tag.startsWith("each:")) {
                Node n = new Node(tag);
                top.add(n);
                stack.add(n);
            } else {
                throw new IllegalStateException("unknown tag " + tag);
            }
        }
        stack.get(0).add(new Node("text:" + text.substring(at)));
        if (stack.size() != 1) {
            throw new IllegalStateException("not closed: " + stack.get(stack.size() - 1).tag);
        }
        return stack.get(0);
    }

    private static void render(List<Node> nodes, Data data, Map<String, Data> locals,
            Appendable out) throws IOException {
        for (Node n : nodes) {
            if (n.tag.startsWith("text:")) {
                out.append(n.tag, "text:".length(), n.tag.length());
                continue;
            }
            String arg = n.tag.substring(n.tag.indexOf(':') + 1).strip();
            if (n.tag.startsWith("var:")) {
                String v = value(arg, data, locals);
                out.append(v == null ? "" : v);
            } else if (n.tag.startsWith("if:")) {
                render(isTrue(arg, data, locals) ? n.body : n.otherwise, data, locals, out);
            } else {
                int eq = arg.indexOf('=');
                String name = arg.substring(0, eq).strip();
                Data list = find(arg.substring(eq + 1).strip(), data, locals);
                for (Data child : list == null ? List.<Data>of() : list.children()) {
                    Map<String, Data> inner = new HashMap<>(locals);
                    inner.put(name, child);
                    render(n.body, data, inner, out);
                }
            }
        }
    }

    private static boolean isTrue(String expr, Data data, Map<String, Data> locals) {
        String[] sides = expr.split("==");
        String v = value(sides[0].strip(), data, locals);
        if (sides.length == 2) {
            return v != null && v.equals(value(sides[1].strip(), data, locals));
        }
        return v != null && !v.isEmpty() && !v.equals("0");
    }

    private static String value(String path, Data data, Map<String, Data> locals) {
        Data d = find(path, data, locals);
        return d == null ? null : d.getValue();
    }

    private static Data find(String path, Data data, Map<String, Data> locals) {
        int dot = path.indexOf('.');
        Data local = locals.get(dot < 0 ? path : path.substring(0, dot));
        if (local != null) {
            return dot < 0 ? local : local.getChild(path.substring(dot + 1));
        }
        return data.getChild(path);
    }
}
