package org.andruna.server;

import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.function.Function;

/**
 * The SQL selections and sort orders apps pass to the media store, evaluated
 * on its rows (ADR 0256): comparisons, {@code LIKE}, {@code GLOB}, {@code
 * IN}, {@code BETWEEN}, {@code IS [NOT] NULL}, joined with {@code AND},
 * {@code OR} and {@code NOT}, in parentheses, with {@code ?} and literals.
 * It is no database: a selection can only choose among the rows it is given,
 * and what this does not know throws {@code IllegalArgumentException}.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class MediaSelection {
    /** A row: the value of each column (String, Number or null). */
    interface Columns extends Function<String, Object> {
    }

    private interface Eval {
        Object of(Columns row);
    }

    /**
     * An expression. It knows how deep it is, so that what an app nests or
     * chains cannot use up the stack of the thread that evaluates it.
     */
    private static final class Value {
        private final Eval mEval;
        private final int mHeight;

        Value(Eval eval, Value... parts) {
            this(eval, List.of(parts));
        }

        Value(Eval eval, List<Value> parts) {
            int h = 0;
            for (Value p : parts) {
                h = Math.max(h, p.mHeight);
            }
            if (h >= MAX_DEPTH) {
                throw unknown("too deep");
            }
            mEval = eval;
            mHeight = h + 1;
        }

        Object of(Columns row) {
            return mEval.of(row);
        }
    }

    /** What is longer, has more words or is deeper is refused. */
    private static final int MAX_LENGTH = 1 << 18;
    private static final int MAX_TOKENS = 20_000;
    private static final int MAX_DEPTH = 64;

    private final Value mWhole;
    private final java.util.Set<String> mColumns;

    private MediaSelection(Value whole, java.util.Set<String> columns) {
        mWhole = whole;
        mColumns = columns;
    }

    static MediaSelection parse(String selection, String[] args) {
        return parse(selection, args, c -> true, false);
    }

    /**
     * The selection, or null for one that takes every row. {@code known}
     * says whether there is a column (in small letters): with another one a
     * selection is refused, as by SQLite, and does not match by accident.
     * SQLite takes an unknown name in double quotes for a text; {@code
     * strict}, for what changes items, refuses that too.
     */
    static MediaSelection parse(String selection, String[] args,
            java.util.function.Predicate<String> known, boolean strict) {
        if (selection == null || selection.isBlank()) {
            return null;
        }
        Parser p = new Parser(selection, args);
        p.mKnown = known;
        p.mStrict = strict;
        Value v = p.or();
        p.end();
        return new MediaSelection(v, p.mColumns);
    }

    /** Whether the answer depends on {@code column}. */
    boolean uses(String column) {
        return mColumns.contains(column);
    }

    boolean test(Columns row) {
        return Boolean.TRUE.equals(truth(mWhole.of(row)));
    }

    // --- values ----------------------------------------------------------------

    /** SQL's truth of a value: null is unknown. */
    private static Boolean truth(Object v) {
        if (v == null || v instanceof Boolean) {
            return (Boolean) v;
        }
        Double d = number(v);
        return d != null && d != 0;
    }

    private static Double number(Object v) {
        if (v instanceof Number) {
            return ((Number) v).doubleValue();
        }
        if (v instanceof Boolean) {
            return (Boolean) v ? 1.0 : 0.0;
        }
        try {
            // Not Java's own forms (5d, 0x1p3, NaN).
            String s = v == null ? "" : v.toString().trim();
            return s.isEmpty() || !s.matches("[-+]?[0-9.]+([eE][-+]?[0-9]+)?") ? null
                    : Double.valueOf(s);
        } catch (NumberFormatException e) {
            return null;
        }
    }

    /** As SQLite with a column's affinity: numbers as numbers, texts as texts. */
    private static int compare(Object a, Object b) {
        if (a instanceof Long && b instanceof Long) {
            return Long.compare((Long) a, (Long) b);
        }
        boolean numeric = a instanceof Number || b instanceof Number || a instanceof Boolean
                || b instanceof Boolean;
        if (numeric) {
            Double x = number(a);
            Double y = number(b);
            if (x != null && y != null) {
                return Double.compare(x, y);
            }
            // A number is less than any text.
            return x != null ? -1 : y != null ? 1 : a.toString().compareTo(b.toString());
        }
        return a.toString().compareTo(b.toString());
    }

    /**
     * SQLite's {@code LIKE} ({@code %}, {@code _}, ASCII case folded) and
     * {@code GLOB} ({@code *}, {@code ?}, {@code [a-z]}, {@code [^a-z]}, as
     * written; with {@code any} being {@code *}). Its cost is at most
     * the product of the lengths.
     */
    static boolean matches(String s, String pattern, char any, char one, int escape,
            boolean fold) {
        int i = 0;
        int j = 0;
        int star = -1;
        int from = 0;
        while (i < s.length()) {
            boolean literal = j < pattern.length() && pattern.charAt(j) == escape
                    && j + 1 < pattern.length();
            char p = j < pattern.length() ? pattern.charAt(literal ? j + 1 : j) : 0;
            int behind = any == '*' && p == '[' ? set(pattern, j, s.charAt(i)) : 0;
            if (j < pattern.length() && !literal && p == any) {
                star = j++;
                from = i;
            } else if (behind > 0) {
                i++;
                j = behind;
            } else if (behind == 0 && j < pattern.length() && (!literal && p == one
                    || same(p, s.charAt(i), fold))) {
                i++;
                j += literal ? 2 : 1;
            } else if (star >= 0) {
                j = star + 1;
                i = ++from;
            } else {
                return false;
            }
        }
        while (j < pattern.length() && pattern.charAt(j) == any) {
            j++;
        }
        return j == pattern.length();
    }

    /**
     * Where the pattern goes on behind the set at {@code j} when {@code c} is
     * in it, else -1 (also for one that does not end).
     */
    private static int set(String pattern, int j, char c) {
        int k = j + 1;
        boolean not = k < pattern.length() && pattern.charAt(k) == '^';
        if (not) {
            k++;
        }
        boolean in = false;
        for (int first = k; k < pattern.length(); k++) {
            char p = pattern.charAt(k);
            if (p == ']' && k > first) {
                return in != not ? k + 1 : -1;
            }
            if (k + 2 < pattern.length() && pattern.charAt(k + 1) == '-'
                    && pattern.charAt(k + 2) != ']') {
                in |= p <= c && c <= pattern.charAt(k + 2);
                k += 2;
            } else {
                in |= p == c;
            }
        }
        return -1;
    }

    private static boolean same(char a, char b, boolean fold) {
        return a == b || fold && lower(a) == lower(b);
    }

    private static char lower(char c) {
        return c >= 'A' && c <= 'Z' ? (char) (c + 32) : c;
    }

    // --- parsing ---------------------------------------------------------------

    private static IllegalArgumentException unknown(String what) {
        return new IllegalArgumentException("selection: " + what);
    }

    /** One token: its kind is {@code 'w'} word, {@code 'q'} name in double quotes, {@code 'b'}
     * in backticks or brackets, {@code 's'} text, {@code 'n'} number, {@code '?'} argument, {@code 'o'} operator. */
    private static final class Token {
        final char kind;
        final String text;

        Token(char kind, String text) {
            this.kind = kind;
            this.text = text;
        }

        boolean is(String word) {
            return (kind == 'w' || kind == 'o') && text.equalsIgnoreCase(word);
        }
    }

    private static List<Token> tokens(String s) {
        if (s.length() > MAX_LENGTH) {
            throw unknown("too long");
        }
        List<Token> out = new ArrayList<>();
        int i = 0;
        while (i < s.length()) {
            if (out.size() == MAX_TOKENS) {
                throw unknown("too long");
            }
            char c = s.charAt(i);
            if (Character.isWhitespace(c)) {
                i++;
            } else if (c == '\'' || c == '"' || c == '`' || c == '[') {
                char close = c == '[' ? ']' : c;
                StringBuilder b = new StringBuilder();
                for (i++; ; i++) {
                    if (i >= s.length()) {
                        throw unknown("open quote");
                    }
                    if (s.charAt(i) != close) {
                        b.append(s.charAt(i));
                    } else if (c != '[' && i + 1 < s.length() && s.charAt(i + 1) == close) {
                        b.append(close);
                        i++;
                    } else {
                        i++;
                        break;
                    }
                }
                out.add(new Token(c == '\'' ? 's' : c == '"' ? 'q' : 'b', b.toString()));
            } else if (c >= '0' && c <= '9' || c == '.' && i + 1 < s.length()
                    && Character.isDigit(s.charAt(i + 1))) {
                int from = i;
                while (i < s.length() && (Character.isLetterOrDigit(s.charAt(i))
                        || s.charAt(i) == '.')) {
                    i++;
                }
                out.add(new Token('n', s.substring(from, i)));
            } else if (Character.isLetter(c) || c == '_') {
                int from = i;
                while (i < s.length() && (Character.isLetterOrDigit(s.charAt(i))
                        || s.charAt(i) == '_')) {
                    i++;
                }
                out.add(new Token('w', s.substring(from, i)));
            } else if (c == '?') {
                i++;
                int from = i;
                while (i < s.length() && Character.isDigit(s.charAt(i))) {
                    i++;
                }
                out.add(new Token('?', s.substring(from, i)));
            } else {
                String two = i + 2 <= s.length() ? s.substring(i, i + 2) : "";
                if (List.of("<=", ">=", "!=", "<>", "==").contains(two)) {
                    out.add(new Token('o', two));
                    i += 2;
                } else if ("=<>(),.-+*/%".indexOf(c) >= 0) {
                    out.add(new Token('o', String.valueOf(c)));
                    i++;
                } else {
                    throw unknown("character " + c);
                }
            }
        }
        return out;
    }

    private static final class Parser {
        private final List<Token> mTokens;
        private final String[] mArgs;
        private int mAt;
        private int mNext;
        private int mDepth;
        private java.util.function.Predicate<String> mKnown = c -> true;
        private boolean mStrict;
        private final java.util.Set<String> mColumns = new java.util.HashSet<>();

        Parser(String s, String[] args) {
            mTokens = tokens(s);
            mArgs = args;
        }

        private Token peek() {
            return mAt < mTokens.size() ? mTokens.get(mAt) : new Token('e', "the end");
        }

        private boolean take(String word) {
            if (peek().is(word)) {
                mAt++;
                return true;
            }
            return false;
        }

        private void need(String word) {
            if (!take(word)) {
                throw unknown("expected " + word + " and not " + peek().text);
            }
        }

        void end() {
            if (mAt < mTokens.size()) {
                throw unknown("unexpected " + peek().text);
            }
        }

        Value or() {
            deeper();
            List<Value> all = new ArrayList<>();
            do {
                all.add(and());
            } while (take("OR"));
            mDepth--;
            return all.size() == 1 ? all.get(0) : new Value(row -> any(all, row, true), all);
        }

        /** Each expression inside another one; the parser calls itself for it. */
        private void deeper() {
            if (++mDepth > MAX_DEPTH) {
                throw unknown("too deep");
            }
        }

        private Value and() {
            List<Value> all = new ArrayList<>();
            do {
                all.add(not());
            } while (take("AND"));
            return all.size() == 1 ? all.get(0) : new Value(row -> any(all, row, false), all);
        }

        /** OR ({@code stop} true) and AND (false), with SQL's unknown. */
        private static Boolean any(List<Value> all, Columns row, boolean stop) {
            Boolean out = !stop;
            for (Value v : all) {
                Boolean b = truth(v.of(row));
                if (b == null) {
                    out = null;
                } else if (b == stop) {
                    return stop;
                }
            }
            return out;
        }

        private Value not() {
            boolean odd = false;
            while (take("NOT")) {
                odd = !odd;
            }
            Value v = predicate();
            return odd ? negate(v) : v;
        }

        private static Value negate(Value v) {
            return new Value(row -> {
                Boolean b = truth(v.of(row));
                return b == null ? null : !b;
            }, v);
        }

        private Value predicate() {
            Value left = sum();
            while (true) {
                Token t = peek();
                if (take("IS")) {
                    boolean not = take("NOT");
                    Value v = left;
                    if (peek().is("TRUE") || peek().is("FALSE")) {
                        Boolean want = peek().is("TRUE");
                        mAt++;
                        left = new Value(row -> want.equals(truth(v.of(row))) != not, v);
                        continue;
                    }
                    Value right = sum();
                    left = new Value(row -> {
                        Object a = v.of(row);
                        Object b = right.of(row);
                        boolean same = a == null || b == null ? a == b : compare(a, b) == 0;
                        return same != not;
                    }, v, right);
                    continue;
                }
                if (take("ISNULL") || take("NOTNULL")) {
                    boolean not = t.is("NOTNULL");
                    Value v = left;
                    left = new Value(row -> (v.of(row) == null) != not, v);
                    continue;
                }
                int back = mAt;
                boolean not = take("NOT");
                Value v = positive(left);
                if (v == null) {
                    mAt = back;
                    if (not) {
                        throw unknown("unexpected NOT");
                    }
                    return left;
                }
                left = not ? negate(v) : v;
            }
        }

        /** What follows {@code left} as a test of it; null when nothing does. */
        private Value positive(Value left) {
            Token t = peek();
            if (take("LIKE") || take("GLOB")) {
                boolean glob = t.is("GLOB");
                Value pattern = sum();
                Value escape = !glob && take("ESCAPE") ? sum() : null;
                return new Value(row -> {
                    Object a = left.of(row);
                    Object b = pattern.of(row);
                    if (a == null || b == null) {
                        return null;
                    }
                    Object e = escape != null ? escape.of(row) : null;
                    int esc = e != null && e.toString().length() == 1 ? e.toString().charAt(0) : -1;
                    return glob ? matches(a.toString(), b.toString(), '*', '?', -1, false)
                            : matches(a.toString(), b.toString(), '%', '_', esc, true);
                }, escape != null ? new Value[] {left, pattern, escape}
                        : new Value[] {left, pattern});
            }
            if (take("BETWEEN")) {
                Value low = sum();
                need("AND");
                Value high = sum();
                return new Value(row -> {
                    Object v = left.of(row);
                    Object a = low.of(row);
                    Object b = high.of(row);
                    return v == null || a == null || b == null ? null
                            : compare(v, a) >= 0 && compare(v, b) <= 0;
                }, left, low, high);
            }
            if (take("IN")) {
                need("(");
                List<Value> list = new ArrayList<>();
                while (!take(")")) {
                    if (!list.isEmpty()) {
                        need(",");
                    }
                    list.add(sum());
                }
                List<Value> parts = new ArrayList<>(list);
                parts.add(left);
                return new Value(row -> {
                    Object v = left.of(row);
                    if (v == null) {
                        return list.isEmpty() ? Boolean.FALSE : null;
                    }
                    Boolean out = false;
                    for (Value x : list) {
                        Object o = x.of(row);
                        if (o == null) {
                            out = null;
                        } else if (compare(v, o) == 0) {
                            return true;
                        }
                    }
                    return out;
                }, parts);
            }
            if (t.kind != 'o' || !List.of("=", "==", "!=", "<>", "<", ">", "<=", ">=")
                    .contains(t.text)) {
                return null;
            }
            mAt++;
            Value right = sum();
            String op = t.text;
            return new Value(row -> {
                Object a = left.of(row);
                Object b = right.of(row);
                if (a == null || b == null) {
                    return null;
                }
                int c = compare(a, b);
                return switch (op) {
                    case "=", "==" -> c == 0;
                    case "!=", "<>" -> c != 0;
                    case "<" -> c < 0;
                    case ">" -> c > 0;
                    case "<=" -> c <= 0;
                    default -> c >= 0;
                };
            }, left, right);
        }

        private Value sum() {
            Value left = product();
            while (peek().is("+") || peek().is("-")) {
                left = arithmetic(left, mTokens.get(mAt++).text.charAt(0), product());
            }
            return left;
        }

        private Value product() {
            Value left = operand();
            while (peek().is("*") || peek().is("/") || peek().is("%")) {
                left = arithmetic(left, mTokens.get(mAt++).text.charAt(0), operand());
            }
            return left;
        }

        private static Value arithmetic(Value left, char op, Value right) {
            return new Value(row -> {
                Object a = left.of(row);
                Object b = right.of(row);
                if (a == null || b == null) {
                    return null;
                }
                Double x = number(a);
                Double y = number(b);
                double p = x != null ? x : 0;
                double q = y != null ? y : 0;
                boolean whole = p == Math.rint(p) && q == Math.rint(q);
                switch (op) {
                    case '+':
                        p += q;
                        break;
                    case '-':
                        p -= q;
                        break;
                    case '*':
                        p *= q;
                        break;
                    default:
                        if (q == 0) {
                            return null;
                        }
                        p = op == '%' ? p % q : p / q;
                }
                return whole ? (Object) (long) p : (Object) p;
            }, left, right);
        }

        private Value operand() {
            Token t = peek();
            mAt++;
            switch (t.kind) {
                case 's':
                    return new Value(row -> t.text);
                case 'n': {
                    Object n;
                    try {
                        n = t.text.matches("[0-9]+") ? (Object) Long.valueOf(t.text)
                                : (Object) Double.valueOf(t.text);
                    } catch (NumberFormatException e) {
                        throw unknown("number " + t.text);
                    }
                    return new Value(row -> n);
                }
                case '?': {
                    int i = mNext;
                    if (!t.text.isEmpty()) {
                        if (t.text.length() > 6) {
                            throw unknown("argument " + t.text);
                        }
                        i = Integer.parseInt(t.text) - 1;
                    }
                    mNext = Math.max(mNext, i + 1);
                    if (i < 0 || mArgs == null || i >= mArgs.length) {
                        throw unknown("too few arguments");
                    }
                    String a = mArgs[i];
                    return new Value(row -> a);
                }
                case 'b':
                    return column(t.text);
                case 'q':
                    if (!mStrict && !peek().is(".") && !mKnown.test(t.text.toLowerCase(Locale.ROOT))) {
                        // To SQLite a quoted name that no column has is a text.
                        return new Value(row -> t.text);
                    }
                    return column(t.text);
                case 'o':
                    if (t.text.equals("(")) {
                        Value v = or();
                        need(")");
                        return v;
                    }
                    if (t.text.equals("-") || t.text.equals("+")) {
                        deeper();
                        Value v = operand();
                        mDepth--;
                        return t.text.equals("+") ? v : arithmetic(new Value(row -> 0L), '-', v);
                    }
                    break;
                case 'w': {
                    String w = t.text.toUpperCase(Locale.ROOT);
                    if (w.equals("NULL")) {
                        return new Value(row -> null);
                    }
                    if ((w.equals("TRUE") || w.equals("FALSE")) && !peek().is(".")) {
                        return new Value(row -> w.equals("TRUE") ? 1L : 0L);
                    }
                    if (peek().is("(")) {
                        return function(w);
                    }
                    if (!List.of("AND", "OR", "NOT", "IN", "IS", "LIKE", "BETWEEN", "SELECT",
                            "GROUP", "ORDER", "UNION", "CASE", "EXISTS", "CAST").contains(w)) {
                        return column(t.text);
                    }
                    break;
                }
                default:
                    break;
            }
            throw unknown("unexpected " + t.text);
        }

        /** The functions apps use in selections. */
        private Value function(String name) {
            need("(");
            deeper();
            List<Value> args = new ArrayList<>();
            while (!take(")")) {
                if (!args.isEmpty()) {
                    need(",");
                }
                args.add(sum());
            }
            mDepth--;
            if (List.of("IFNULL", "COALESCE").contains(name) && args.size() >= 2) {
                return new Value(row -> {
                    for (Value a : args) {
                        Object o = a.of(row);
                        if (o != null) {
                            return o;
                        }
                    }
                    return null;
                }, args);
            }
            if (args.size() != 1) {
                throw unknown("function " + name);
            }
            Value a = args.get(0);
            Function<Object, Object> f = switch (name) {
                case "LOWER" -> o -> o.toString().toLowerCase(Locale.ROOT);
                case "UPPER" -> o -> o.toString().toUpperCase(Locale.ROOT);
                case "LENGTH" -> o -> (long) o.toString().length();
                case "TRIM" -> o -> o.toString().trim();
                default -> throw unknown("function " + name);
            };
            return new Value(row -> {
                Object o = a.of(row);
                return o == null ? null : f.apply(o);
            }, a);
        }

        /** A column, whose name may have its table's before it. */
        private Value column(String name) {
            String last = name;
            while (take(".")) {
                Token t = peek();
                if (t.kind != 'w' && t.kind != 'q' && t.kind != 'b') {
                    throw unknown("column " + name);
                }
                last = t.text;
                mAt++;
            }
            String c = last.toLowerCase(Locale.ROOT);
            if (!mKnown.test(c)) {
                throw unknown("no column " + c);
            }
            mColumns.add(c);
            return new Value(row -> row.apply(c));
        }
    }

    // --- the order -------------------------------------------------------------

    /** An {@code ORDER BY}, and the limit and offset that apps write behind it. */
    static final class Order {
        /** Null: as the rows come. */
        Comparator<Columns> by;
        /** -1: none. */
        int limit = -1;
        int offset;
    }

    static Order order(String sort) {
        Order out = new Order();
        if (sort == null || sort.isBlank()) {
            return out;
        }
        Parser p = new Parser(sort, null);
        List<Comparator<Columns>> all = new ArrayList<>();
        while (p.mAt < p.mTokens.size() && !p.peek().is("LIMIT")) {
            if (!all.isEmpty()) {
                p.need(",");
            }
            Value v = p.or();
            boolean fold = false;
            if (p.take("COLLATE")) {
                fold = !p.peek().is("BINARY");
                p.mAt++;
            }
            Comparator<Columns> one = comparator(v, fold);
            if (p.take("DESC")) {
                one = one.reversed();
            } else {
                p.take("ASC");
            }
            if (p.take("NULLS")) {
                throw unknown("NULLS");
            }
            all.add(one);
        }
        if (!all.isEmpty()) {
            // Not one inside the other, however many there are.
            out.by = (x, y) -> {
                int c = 0;
                for (int i = 0; c == 0 && i < all.size(); i++) {
                    c = all.get(i).compare(x, y);
                }
                return c;
            };
        }
        if (p.take("LIMIT")) {
            out.limit = whole(p);
            if (p.take("OFFSET")) {
                out.offset = whole(p);
            } else if (p.take(",")) {
                // LIMIT offset, count.
                out.offset = out.limit;
                out.limit = whole(p);
            }
        }
        p.end();
        return out;
    }

    private static int whole(Parser p) {
        Object v = p.sum().of(c -> null);
        if (!(v instanceof Long)) {
            throw unknown("limit");
        }
        long n = (Long) v;
        return (int) Math.max(-1, Math.min(n, Integer.MAX_VALUE));
    }

    private static Comparator<Columns> comparator(Value v, boolean fold) {
        return (x, y) -> {
            Object a = v.of(x);
            Object b = v.of(y);
            if (a == null || b == null) {
                return a == b ? 0 : a == null ? -1 : 1;
            }
            return fold && a instanceof String && b instanceof String
                    ? ((String) a).compareToIgnoreCase((String) b) : compare(a, b);
        };
    }
}
