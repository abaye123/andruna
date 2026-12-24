package org.andruna.documents;

/** {@code documentLaunchMode="always"}. */
public class AlwaysActivity extends Base {
    @Override
    String name() {
        return "always";
    }

    @Override
    boolean pressed(int code) {
        return false;
    }
}
