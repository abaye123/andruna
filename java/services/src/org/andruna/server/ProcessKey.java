package org.andruna.server;

/**
 * The identity of an app process over all its runs (ADR 0262): the package
 * and the resolved name of the process in its manifest. The main process has
 * {@code ApplicationInfo.processName}, a private one {@code package:name}.
 * Two packages can name a process alike, so the name alone is no key.
 *
 * <p>Plain Java, so the host tests run it.
 */
public final class ProcessKey {
    public final String packageName;
    public final String processName;

    public ProcessKey(String packageName, String processName) {
        if (packageName == null || processName == null) {
            throw new NullPointerException("packageName or processName");
        }
        this.packageName = packageName;
        this.processName = processName;
    }

    /** The key {@link #toString} wrote; neither name has a slash. */
    static ProcessKey parse(String text) {
        int i = text.indexOf('/');
        return new ProcessKey(text.substring(0, i), text.substring(i + 1));
    }

    @Override
    public boolean equals(Object o) {
        return o instanceof ProcessKey && ((ProcessKey) o).packageName.equals(packageName)
                && ((ProcessKey) o).processName.equals(processName);
    }

    @Override
    public int hashCode() {
        return 31 * packageName.hashCode() + processName.hashCode();
    }

    @Override
    public String toString() {
        return packageName + "/" + processName;
    }
}
