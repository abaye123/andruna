package org.andruna.hello;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;

import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.Mac;
import javax.crypto.SecretKey;

/**
 * The keys of the Windows Hello test app (crates/andruna-sysd/tests/hello_app.rs),
 * made as apps make keys that need the user's authentication: an AES key, an
 * EC key and an HMAC key for every use (setUserAuthenticationParameters
 * with timeout 0, unlocked by a BiometricPrompt with a CryptoObject), and
 * an AES key usable for 30 s after a verification with the device
 * credential (AUTH_DEVICE_CREDENTIAL).
 */
final class Keys {
    static final String TAG = "HelloTest";
    static final String CIPHER = "hello-cipher";
    static final String SIGNATURE = "hello-signature";
    static final String MAC = "hello-mac";
    static final String TIMED = "hello-timed";
    /** Biometric (strong) or the device credential, as banking apps ask. */
    static final int PER_USE_TYPES =
            KeyProperties.AUTH_BIOMETRIC_STRONG | KeyProperties.AUTH_DEVICE_CREDENTIAL;

    private Keys() {}

    static void report(String s) {
        Log.w(TAG, "hello: " + s);
    }

    static KeyStore store() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        return ks;
    }

    /** Makes the four keys, replacing keys of an earlier run. */
    static void generate() throws Exception {
        KeyStore ks = store();
        for (String a : new String[] {CIPHER, SIGNATURE, MAC, TIMED}) {
            if (ks.containsAlias(a)) {
                ks.deleteEntry(a);
            }
        }
        KeyGenerator aes = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES,
                "AndroidKeyStore");
        aes.init(new KeyGenParameterSpec.Builder(CIPHER,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0, PER_USE_TYPES)
                .build());
        aes.generateKey();
        KeyPairGenerator ec = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC,
                "AndroidKeyStore");
        ec.initialize(new KeyGenParameterSpec.Builder(SIGNATURE, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0, PER_USE_TYPES)
                .build());
        ec.generateKeyPair();
        KeyGenerator hmac = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_HMAC_SHA256,
                "AndroidKeyStore");
        hmac.init(new KeyGenParameterSpec.Builder(MAC, KeyProperties.PURPOSE_SIGN)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0, PER_USE_TYPES)
                .build());
        hmac.generateKey();
        KeyGenerator timed = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES,
                "AndroidKeyStore");
        timed.init(new KeyGenParameterSpec.Builder(TIMED,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(30, KeyProperties.AUTH_DEVICE_CREDENTIAL)
                .build());
        timed.generateKey();
    }

    static Cipher cipher(String alias) throws Exception {
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.ENCRYPT_MODE, (SecretKey) store().getKey(alias, null));
        return c;
    }

    static Signature signature() throws Exception {
        Signature s = Signature.getInstance("SHA256withECDSA");
        s.initSign((PrivateKey) store().getKey(SIGNATURE, null));
        return s;
    }

    static Mac mac() throws Exception {
        Mac m = Mac.getInstance("HmacSHA256");
        m.init((SecretKey) store().getKey(MAC, null));
        return m;
    }

    /** Whether the public key of the EC key verifies {@code sig} of {@code data}. */
    static boolean verifies(byte[] data, byte[] sig) throws Exception {
        Signature v = Signature.getInstance("SHA256withECDSA");
        v.initVerify(store().getCertificate(SIGNATURE).getPublicKey());
        v.update(data);
        return v.verify(sig);
    }

    /** The simple name of {@code e}'s class, and of its cause's. */
    static String name(Throwable e) {
        String n = e.getClass().getSimpleName();
        return e.getCause() != null ? n + "/" + e.getCause().getClass().getSimpleName() : n;
    }
}
