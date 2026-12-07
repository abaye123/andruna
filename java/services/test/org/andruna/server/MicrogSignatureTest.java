package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.HexFormat;
import java.util.List;

/**
 * Host test of {@link MicrogSignature}: Google's certificate is presented
 * for microG's two packages signed by microG's key, and for nothing else;
 * the certificate is Google's public one; microG's digest is the one
 * {@code microg.json} pins (its path is the argument). Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class MicrogSignatureTest {
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (got == null ? want != null : !got.equals(want)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got + " (want " + want + ")");
        }
    }

    public static void main(String[] args) throws Exception {
        String microg = MicrogSignature.MICROG_SIGNER;
        String other = "0".repeat(64);

        // microG's packages signed by microG's key.
        same(MicrogSignature.applies("com.google.android.gms", List.of(microg)), true, "GmsCore");
        same(MicrogSignature.applies("com.android.vending", List.of(microg)), true, "Companion");
        // microG's names, another key: nothing.
        same(MicrogSignature.applies("com.google.android.gms", List.of(other)), false,
                "GmsCore name, another key");
        same(MicrogSignature.applies("com.android.vending", List.of(other)), false,
                "Companion name, another key");
        // microG's key and another one: nothing.
        same(MicrogSignature.applies("com.google.android.gms", List.of(microg, other)), false,
                "two signers");
        // No signer reported: nothing.
        same(MicrogSignature.applies("com.google.android.gms", List.of()), false, "no signer");
        same(MicrogSignature.applies("com.google.android.gms", null), false, "unknown signer");
        // Another package signed by microG's key: nothing.
        same(MicrogSignature.applies("org.example.app", List.of(microg)), false,
                "another package, microG's key");
        same(MicrogSignature.applies("com.google.android.gsf", List.of(microg)), false,
                "another Google name, microG's key");
        same(MicrogSignature.applies(null, List.of(microg)), false, "no package");

        // The certificate is Google's public one.
        byte[] der = MicrogSignature.googleCertificate();
        String digest = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(der));
        same(digest, "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83",
                "certificate SHA-256");
        X509Certificate cert = (X509Certificate) CertificateFactory.getInstance("X.509")
                .generateCertificate(new ByteArrayInputStream(der));
        same(cert.getSubjectX500Principal().getName(),
                "CN=Android,OU=Android,O=Google Inc.,L=Mountain View,ST=California,C=US",
                "certificate subject");

        // The pin and the system server name the same key.
        if (args.length > 0) {
            String pin = Files.readString(Path.of(args[0]), StandardCharsets.UTF_8);
            same(pin.contains("\"signer\": \"" + microg + "\""), true,
                    "microg.json pins " + microg);
        } else {
            sFailures++;
            System.out.println("FAIL no microg.json given");
        }

        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("MicrogSignatureTest: ok");
    }
}
