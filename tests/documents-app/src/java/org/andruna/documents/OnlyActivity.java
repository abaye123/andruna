package org.andruna.documents;

/** {@code launchMode="singleInstance"}. */
public class OnlyActivity extends Base {
    @Override
    String name() {
        return "only";
    }

    @Override
    boolean pressed(int code) {
        return false;
    }
}
