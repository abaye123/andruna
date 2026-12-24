package org.andruna.documents;

/** A page of whatever started it, in its task. */
public class PageActivity extends Base {
    @Override
    String name() {
        return "page";
    }

    @Override
    boolean pressed(int code) {
        return false;
    }
}
