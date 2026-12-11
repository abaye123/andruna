package com.google.common.base;

/** Build tool only: what AppSearch's safeparcel annotation processor uses of Guava's Joiner. */
public final class Joiner {
    private final String mSeparator;

    private Joiner(String separator) {
        mSeparator = separator;
    }

    public static Joiner on(String separator) {
        return new Joiner(separator);
    }

    public StringBuilder appendTo(StringBuilder out, Iterable<?> parts) {
        String separator = "";
        for (Object part : parts) {
            out.append(separator).append(part);
            separator = mSeparator;
        }
        return out;
    }
}
