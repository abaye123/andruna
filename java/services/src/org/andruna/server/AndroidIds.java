package org.andruna.server;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.Collection;
import java.util.HashMap;
import java.util.Map;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.regex.Pattern;

import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/**
 * {@code Settings.Secure.ANDROID_ID} as Android 8 and later give it: 16
 * hex digits, the same for the apps of one signing key and different
 * between signing keys, users and installations of Andruna. As Android's
 * SettingsProvider makes them: the first 64 bits of an HMAC-SHA256 of the
 * app's signing certificates under a random key of the user, kept per app
 * until it is uninstalled (so an app's value survives a change of its
 * signing key), and the same again after a reinstall.
 *
 * <p>The key and the values are in a file of the system server's data,
 * which no app can read:
 *
 * <pre>
 * andruna-android-ids 1
 * key &lt;64 hex digits&gt;
 * &lt;package&gt; &lt;16 hex digits&gt;
 * </pre>
 *
 * <p>Plain Java, so the host tests run it.
 */
public final class AndroidIds {
    private static final String HEADER = "andruna-android-ids 1";
    private static final Pattern KEY = Pattern.compile("[0-9a-f]{64}");
    private static final Pattern ID = Pattern.compile("[0-9a-f]{16}");

    private final File mFile;
    private final Map<String, String> mIds = new HashMap<>();
    /** The user's key in hex; null until it is first needed. */
    private String mKey;

    /** Values kept in {@code file} (null: in memory only), read from it now. */
    public AndroidIds(File file) {
        mFile = file;
        load();
    }

    /**
     * The value for {@code pkg}, signed with {@code signers} (SHA-256
     * digests of its certificates). Without a known signer the value is
     * the package's own. Throws when a new value cannot be stored: it
     * would be another one after the next start.
     */
    public synchronized String get(String pkg, Collection<String> signers) throws IOException {
        String id = mIds.get(pkg);
        if (id != null) {
            return id;
        }
        String key = mKey;
        if (key == null) {
            byte[] b = new byte[32];
            new SecureRandom().nextBytes(b);
            key = hex(b, b.length);
        }
        id = derive(key, pkg, signers);
        String oldKey = mKey;
        mKey = key;
        mIds.put(pkg, id);
        try {
            save();
        } catch (IOException e) {
            mKey = oldKey;
            mIds.remove(pkg);
            throw e;
        }
        return id;
    }

    /** Forgets an uninstalled package's value. True when it had one. */
    public synchronized boolean forgetPackage(String pkg) {
        if (mIds.remove(pkg) == null) {
            return false;
        }
        try {
            save();
        } catch (IOException e) {
            // The file keeps the line until the next change: a reinstall
            // signed with another key would see the old value until then.
        }
        return true;
    }

    private static String derive(String key, String pkg, Collection<String> signers) {
        try {
            byte[] k = new byte[key.length() / 2];
            for (int i = 0; i < k.length; i++) {
                k[i] = (byte) Integer.parseInt(key.substring(2 * i, 2 * i + 2), 16);
            }
            Mac m = Mac.getInstance("HmacSHA256");
            m.init(new SecretKeySpec(k, m.getAlgorithm()));
            if (signers == null || signers.isEmpty()) {
                update(m, "package:" + pkg);
            } else {
                // In one order, whichever way they are listed.
                for (String s : new TreeSet<>(signers)) {
                    update(m, s);
                }
            }
            return hex(m.doFinal(), 8);
        } catch (GeneralSecurityException e) {
            throw new IllegalStateException("HmacSHA256 is not available", e);
        }
    }

    private static void update(Mac m, String s) {
        byte[] b = s.getBytes(StandardCharsets.UTF_8);
        m.update(ByteBuffer.allocate(4).putInt(b.length).array());
        m.update(b);
    }

    private static String hex(byte[] b, int n) {
        StringBuilder s = new StringBuilder(2 * n);
        for (int i = 0; i < n; i++) {
            s.append(Character.forDigit((b[i] >> 4) & 0xf, 16))
                    .append(Character.forDigit(b[i] & 0xf, 16));
        }
        return s.toString();
    }

    private void load() {
        if (mFile == null || !mFile.isFile()) {
            return;
        }
        try (BufferedReader r = new BufferedReader(new InputStreamReader(
                new FileInputStream(mFile), StandardCharsets.UTF_8))) {
            if (!HEADER.equals(r.readLine())) {
                return;
            }
            String line;
            while ((line = r.readLine()) != null) {
                String[] f = line.trim().split(" ");
                if (f.length != 2) {
                    continue;
                }
                if (f[0].equals("key")) {
                    if (KEY.matcher(f[1]).matches()) {
                        mKey = f[1];
                    }
                } else if (ID.matcher(f[1]).matches()) {
                    mIds.put(f[0], f[1]);
                }
            }
        } catch (IOException e) {
            mIds.clear();
            mKey = null;
        }
    }

    private void save() throws IOException {
        if (mFile == null) {
            return;
        }
        File dir = mFile.getParentFile();
        if (dir != null && !dir.isDirectory() && !dir.mkdirs()) {
            throw new IOException("cannot create " + dir);
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (Writer w = new OutputStreamWriter(new FileOutputStream(tmp),
                StandardCharsets.UTF_8)) {
            w.write(HEADER + "\n");
            if (mKey != null) {
                w.write("key " + mKey + "\n");
            }
            for (Map.Entry<String, String> e : new TreeMap<>(mIds).entrySet()) {
                w.write(e.getKey() + " " + e.getValue() + "\n");
            }
        }
        if (!tmp.renameTo(mFile)) {
            mFile.delete();
            if (!tmp.renameTo(mFile)) {
                throw new IOException("cannot replace " + mFile);
            }
        }
    }
}
