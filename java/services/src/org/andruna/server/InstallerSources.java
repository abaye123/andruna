package org.andruna.server;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.regex.Pattern;

/**
 * The installer of record the user set (ADR 0174): per package, whether
 * the app is reported as installed from Google Play. Kept in a file of the
 * system server's data, so it survives restarts, and forgotten when the
 * package is uninstalled.
 *
 * <pre>
 * andruna-installer-sources 1
 * &lt;package&gt; on|off
 * </pre>
 *
 * <p>A package without a line follows Andruna's curated list
 * ({@code installer-allowlist.json}, given by sysd): it is set when the
 * list names it with the signing certificate it is signed with. The user's
 * {@code on} or {@code off} wins over the list. Plain Java, so the host
 * tests run it.
 */
public final class InstallerSources {
    /** The package reported as the installer when the setting applies. */
    public static final String PLAY_STORE = "com.android.vending";

    /** No choice of the user: the list decides. */
    public static final int FOLLOW_LIST = 0;
    /** The user set the app as installed from Google Play. */
    public static final int ON = 1;
    /** The user turned the setting off (also for an app on the list). */
    public static final int OFF = 2;

    private static final String HEADER = "andruna-installer-sources 1";
    private static final Pattern PACKAGE =
            Pattern.compile("[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+");
    private static final Pattern SHA256 = Pattern.compile("[0-9a-f]{64}");

    private final StateFile mFile;
    private final Map<String, Integer> mChoices = new HashMap<>();
    /** Package to the certificate digests the list names for it. */
    private final Map<String, Set<String>> mList = new HashMap<>();

    /** Choices kept in {@code file} (null: in memory only), read from it now. */
    public InstallerSources(File file) {
        mFile = new StateFile(file);
        load();
    }

    /** Whether {@code name} is a package name this store keeps. */
    public static boolean validPackage(String name) {
        return name != null && name.length() <= 255 && PACKAGE.matcher(name).matches();
    }

    /** The lowercase digest, or null when {@code sha256} is not 64 hex digits. */
    public static String digest(String sha256) {
        if (sha256 == null) {
            return null;
        }
        String d = sha256.toLowerCase(Locale.ROOT);
        return SHA256.matcher(d).matches() ? d : null;
    }

    /**
     * Adds an entry of the curated list. Returns false (and adds nothing)
     * for a malformed package name or digest.
     */
    public synchronized boolean addListEntry(String pkg, String sha256) {
        String d = digest(sha256);
        if (!validPackage(pkg) || d == null) {
            return false;
        }
        mList.computeIfAbsent(pkg, k -> new HashSet<>()).add(d);
        return true;
    }

    /** Whether the list names {@code pkg} with one of {@code certs} (SHA-256 digests). */
    public synchronized boolean listed(String pkg, Collection<String> certs) {
        Set<String> named = mList.get(pkg);
        if (named == null || certs == null) {
            return false;
        }
        for (String c : certs) {
            String d = digest(c);
            if (d != null && named.contains(d)) {
                return true;
            }
        }
        return false;
    }

    /** Whether the list has an entry for {@code pkg}, whatever its certificate. */
    public synchronized boolean hasListEntry(String pkg) {
        return mList.containsKey(pkg);
    }

    /** Takes the list entries and the user's choices of {@code other} over this one's. */
    public void copyFrom(InstallerSources other) {
        Map<String, Set<String>> copy = new HashMap<>();
        Map<String, Integer> choices;
        synchronized (other) {
            other.mList.forEach((k, v) -> copy.put(k, new HashSet<>(v)));
            choices = new HashMap<>(other.mChoices);
        }
        synchronized (this) {
            copy.forEach((k, v) -> mList.computeIfAbsent(k, x -> new HashSet<>()).addAll(v));
        }
        choices.forEach(this::set);
    }

    /** The user's choice for {@code pkg}: {@link #FOLLOW_LIST}, {@link #ON} or {@link #OFF}. */
    public synchronized int choice(String pkg) {
        Integer c = mChoices.get(pkg);
        return c != null ? c : FOLLOW_LIST;
    }

    /**
     * Whether {@code pkg}, signed with {@code certs}, is reported as
     * installed from Google Play: the user's choice, else the list.
     */
    public synchronized boolean applies(String pkg, Collection<String> certs) {
        int c = choice(pkg);
        if (c == ON) {
            return true;
        }
        if (c == OFF) {
            return false;
        }
        return listed(pkg, certs);
    }

    /**
     * Sets the user's choice; {@link #FOLLOW_LIST} removes it. True when it
     * changed (then the file follows).
     */
    public boolean set(String pkg, int choice) {
        if (choice != FOLLOW_LIST && choice != ON && choice != OFF) {
            throw new IllegalArgumentException("not an installer choice: " + choice);
        }
        if (!validPackage(pkg)) {
            throw new IllegalArgumentException("not a package name: " + pkg);
        }
        synchronized (this) {
            if (choice(pkg) == choice) {
                return false;
            }
            if (choice == FOLLOW_LIST) {
                mChoices.remove(pkg);
            } else {
                mChoices.put(pkg, choice);
            }
            mFile.write(this::bytes);
            return true;
        }
    }

    /** Forgets the user's choice for an uninstalled package. True when it had one. */
    public boolean forgetPackage(String pkg) {
        synchronized (this) {
            if (mChoices.remove(pkg) == null) {
                return false;
            }
            mFile.write(this::bytes);
            return true;
        }
    }

    private void load() {
        String[] lines = mFile.readLines();
        if (lines == null || !HEADER.equals(lines[0])) {
            return;
        }
        for (String line : lines) {
            String[] f = line.trim().split(" ");
            if (f.length != 2 || !validPackage(f[0])) {
                continue;
            }
            if (f[1].equals("on")) {
                mChoices.put(f[0], ON);
            } else if (f[1].equals("off")) {
                mChoices.put(f[0], OFF);
            }
        }
    }

    private synchronized byte[] bytes() {
        StringBuilder s = new StringBuilder();
        s.append(HEADER + "\n");
        for (Map.Entry<String, Integer> e : new TreeMap<>(mChoices).entrySet()) {
            s.append(e.getKey() + (e.getValue() == ON ? " on\n" : " off\n"));
        }
        return s.toString().getBytes(StandardCharsets.UTF_8);
    }
}
