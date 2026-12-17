package org.andruna.server;

import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.function.Function;

/**
 * The selections and sort orders of queries on the download manager's
 * provider (ADR 0220), as SQLite evaluates them on Android's database, for
 * the forms DownloadManager and apps write: comparisons of a column with a
 * value or {@code ?} ({@code =}, {@code !=}, {@code <>}, {@code <},
 * {@code <=}, {@code >}, {@code >=}, {@code LIKE}, {@code IN (...)},
 * {@code IS [NOT] NULL}), joined with {@code AND}, {@code OR}, {@code NOT}
 * and parentheses. Numbers compare as numbers, other values as text;
 * {@code LIKE} ignores ASCII case. Anything else is an
 * IllegalArgumentException, as SQLite's syntax error. Plain Java, so the
 * host tests run it.
 */
public final class DownloadQuery {
    private DownloadQuery() {}

    /** A parsed selection: whether a row's columns match. */
    public interface Selection {
        boolean matches(Function<String, Object> row);
    }

    /** Parses {@code selection} with its {@code args}; null or empty matches every row. */
    public static Selection parse(String selection, String[] args) {
        if (selection == null || selection.isBlank()) {
            return row -> true;
        }
        Parser p = new Parser(tokens(selection), args != null ? args : new String[0]);
        Selection s = p.or();
        if (p.at < p.tokens.size()) {
            throw new IllegalArgumentException("near \"" + p.tokens.get(p.at) + "\": syntax error");
        }
        return s;
    }

    /**
     * The order of {@code sortOrder} ({@code "lastmod DESC"}, {@code "_id ASC,
     * title"}); rows without one keep the order they have.
     */
    public static Comparator<Function<String, Object>> order(String sortOrder) {
        Comparator<Function<String, Object>> c = (a, b) -> 0;
        if (sortOrder == null || sortOrder.isBlank()) {
            return c;
        }
        for (String part : sortOrder.split(",")) {
            String[] w = part.trim().split("\\s+");
            if (w.length == 0 || w[0].isEmpty() || w.length > 2) {
                throw new IllegalArgumentException("bad sort order: " + sortOrder);
            }
            String column = w[0];
            boolean desc = false;
            if (w.length == 2) {
                if (w[1].equalsIgnoreCase("DESC")) {
                    desc = true;
                } else if (!w[1].equalsIgnoreCase("ASC")) {
                    throw new IllegalArgumentException("bad sort order: " + sortOrder);
                }
            }
            Comparator<Function<String, Object>> one =
                    (a, b) -> compare(a.apply(column), b.apply(column));
            c = c.thenComparing(desc ? one.reversed() : one);
        }
        return c;
    }

    /** SQLite's order of values: NULL, then numbers, then text. */
    static int compare(Object a, Object b) {
        if (a == null || b == null) {
            return a == null ? (b == null ? 0 : -1) : 1;
        }
        Double x = number(a);
        Double y = number(b);
        if (x != null && y != null) {
            return Double.compare(x, y);
        }
        if (x != null || y != null) {
            return x != null ? -1 : 1;
        }
        return a.toString().compareTo(b.toString());
    }

    private static Double number(Object o) {
        if (o instanceof Number n) {
            return n.doubleValue();
        }
        if (o instanceof Boolean b) {
            return b ? 1.0 : 0.0;
        }
        try {
            String s = o.toString().trim();
            return s.isEmpty() ? null : Double.valueOf(s);
        } catch (NumberFormatException e) {
            return null;
        }
    }

    /** SQLite's LIKE: % any run, _ one character, ASCII case ignored. */
    static boolean like(String value, String pattern) {
        return like(value.toLowerCase(Locale.ROOT), 0, pattern.toLowerCase(Locale.ROOT), 0);
    }

    private static boolean like(String v, int i, String p, int j) {
        while (j < p.length()) {
            char c = p.charAt(j);
            if (c == '%') {
                for (int k = i; k <= v.length(); k++) {
                    if (like(v, k, p, j + 1)) {
                        return true;
                    }
                }
                return false;
            }
            if (i >= v.length() || (c != '_' && c != v.charAt(i))) {
                return false;
            }
            i++;
            j++;
        }
        return i == v.length();
    }

    // --- tokens ---------------------------------------------------------------------

    /** A quoted value keeps its quotes: {@code 'x'}. */
    static List<String> tokens(String s) {
        List<String> out = new ArrayList<>();
        int i = 0;
        while (i < s.length()) {
            char c = s.charAt(i);
            if (Character.isWhitespace(c)) {
                i++;
            } else if (c == '\'' || c == '"') {
                StringBuilder b = new StringBuilder().append('\'');
                int j = i + 1;
                while (true) {
                    if (j >= s.length()) {
                        throw new IllegalArgumentException("unterminated string");
                    }
                    char d = s.charAt(j);
                    if (d == c) {
                        if (j + 1 < s.length() && s.charAt(j + 1) == c) {
                            b.append(c);
                            j += 2;
                            continue;
                        }
                        break;
                    }
                    b.append(d);
                    j++;
                }
                out.add(b.append('\'').toString());
                i = j + 1;
            } else if ("()?,".indexOf(c) >= 0) {
                out.add(String.valueOf(c));
                i++;
            } else if ("=<>!".indexOf(c) >= 0) {
                int j = i + 1;
                if (j < s.length() && "=>".indexOf(s.charAt(j)) >= 0) {
                    j++;
                }
                String op = s.substring(i, j);
                if (op.equals("==")) {
                    op = "=";
                }
                if (op.equals("!")) {
                    throw new IllegalArgumentException("near \"!\": syntax error");
                }
                out.add(op);
                i = j;
            } else if (Character.isLetterOrDigit(c) || c == '_' || c == '-' || c == '.') {
                int j = i;
                while (j < s.length() && (Character.isLetterOrDigit(s.charAt(j))
                        || s.charAt(j) == '_' || s.charAt(j) == '.'
                        || (j == i && s.charAt(j) == '-'))) {
                    j++;
                }
                out.add(s.substring(i, j));
                i = j;
            } else {
                throw new IllegalArgumentException("unrecognized token: \"" + c + "\"");
            }
        }
        return out;
    }

    // --- parsing ----------------------------------------------------------------------

    /** A value: a column, a literal or a bound argument. */
    private interface Value {
        Object of(Function<String, Object> row);
    }

    private static final class Parser {
        final List<String> tokens;
        final String[] args;
        int at;
        int arg;

        Parser(List<String> tokens, String[] args) {
            this.tokens = tokens;
            this.args = args;
        }

        String peek() {
            return at < tokens.size() ? tokens.get(at) : null;
        }

        boolean take(String word) {
            String t = peek();
            if (t != null && t.equalsIgnoreCase(word)) {
                at++;
                return true;
            }
            return false;
        }

        String next() {
            if (at >= tokens.size()) {
                throw new IllegalArgumentException("incomplete input");
            }
            return tokens.get(at++);
        }

        Selection or() {
            Selection left = and();
            while (take("OR")) {
                Selection a = left;
                Selection b = and();
                left = row -> a.matches(row) || b.matches(row);
            }
            return left;
        }

        Selection and() {
            Selection left = not();
            while (take("AND")) {
                Selection a = left;
                Selection b = not();
                left = row -> a.matches(row) && b.matches(row);
            }
            return left;
        }

        Selection not() {
            if (take("NOT")) {
                Selection s = not();
                return row -> !s.matches(row);
            }
            if (take("(")) {
                Selection s = or();
                if (!take(")")) {
                    throw new IllegalArgumentException("expected )");
                }
                return s;
            }
            return comparison();
        }

        Value value() {
            String t = next();
            if (t.equals("?")) {
                if (arg >= args.length) {
                    throw new IllegalArgumentException("not enough selection arguments");
                }
                String v = args[arg++];
                return row -> v;
            }
            if (t.startsWith("'")) {
                String v = t.substring(1, t.length() - 1);
                return row -> v;
            }
            if (number(t) != null && !Character.isLetter(t.charAt(0))) {
                String v = t;
                return row -> v;
            }
            if (t.equalsIgnoreCase("NULL")) {
                return row -> null;
            }
            if (!Character.isLetter(t.charAt(0)) && t.charAt(0) != '_') {
                throw new IllegalArgumentException("near \"" + t + "\": syntax error");
            }
            return row -> row.apply(t);
        }

        Selection comparison() {
            Value left = value();
            if (take("IS")) {
                boolean negate = take("NOT");
                if (!take("NULL")) {
                    throw new IllegalArgumentException("expected NULL");
                }
                return row -> (left.of(row) == null) != negate;
            }
            boolean negate = take("NOT");
            if (take("IN")) {
                if (!take("(")) {
                    throw new IllegalArgumentException("expected (");
                }
                List<Value> list = new ArrayList<>();
                do {
                    list.add(value());
                } while (take(","));
                if (!take(")")) {
                    throw new IllegalArgumentException("expected )");
                }
                return row -> {
                    Object v = left.of(row);
                    boolean in = false;
                    for (Value x : list) {
                        Object o = x.of(row);
                        if (v != null && o != null && compare(v, o) == 0) {
                            in = true;
                            break;
                        }
                    }
                    return in != negate;
                };
            }
            if (take("LIKE")) {
                Value right = value();
                return row -> {
                    Object v = left.of(row);
                    Object p = right.of(row);
                    return v != null && p != null && like(v.toString(), p.toString()) != negate;
                };
            }
            if (negate) {
                throw new IllegalArgumentException("expected IN or LIKE after NOT");
            }
            String op = next();
            Value right = value();
            switch (op) {
                case "=":
                    return row -> cmp(left, right, row, c -> c == 0);
                case "!=":
                case "<>":
                    return row -> cmp(left, right, row, c -> c != 0);
                case "<":
                    return row -> cmp(left, right, row, c -> c < 0);
                case "<=":
                    return row -> cmp(left, right, row, c -> c <= 0);
                case ">":
                    return row -> cmp(left, right, row, c -> c > 0);
                case ">=":
                    return row -> cmp(left, right, row, c -> c >= 0);
                default:
                    throw new IllegalArgumentException("near \"" + op + "\": syntax error");
            }
        }

        private static boolean cmp(Value l, Value r, Function<String, Object> row,
                java.util.function.IntPredicate test) {
            Object a = l.of(row);
            Object b = r.of(row);
            // A comparison with NULL is never true in SQLite.
            return a != null && b != null && test.test(compare(a, b));
        }
    }
}
