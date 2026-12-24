package org.andruna.remote;

/** With {@code android:multiprocess}: every process that asks has its own. */
public class EachProvider extends RemoteProvider {
    @Override
    String what() {
        return "each";
    }
}
