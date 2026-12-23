package org.andruna.server;

/**
 * Which process makes a content provider (ADR 0262), as Android's
 * ContentProviderRecord.canRunHere. Plain Java, so the host tests run it.
 */
final class ProviderPlace {
    private ProviderPlace() {}

    /**
     * Whether {@code caller} makes its own instance of a provider that
     * lives in the process {@code home}: that process does, and with
     * {@code android:multiprocess} each process of the app. Any other caller
     * gets the one instance through Binder.
     */
    static boolean runsIn(ProcessKey home, boolean multiprocess, ProcessKey caller) {
        return caller.packageName.equals(home.packageName)
                && (multiprocess || caller.processName.equals(home.processName));
    }
}
