package org.andruna.server;

import java.util.Base64;
import java.util.List;

/**
 * Google's public signing certificate, presented for microG only (ADR
 * 0179, compatibility policy "microG presented with Google's public
 * signing certificate"). microG's GmsCore ({@code com.google.android.gms})
 * and its Companion ({@code com.android.vending}) need the platform to
 * report Google's certificate for them, so apps that check the services'
 * signature find them. Andruna does this only when the installed package
 * has one of those names <em>and</em> sysd reports microG's certificate as
 * its only signer; any other package, a package with one of those names
 * signed by another key included, gets its own signature as before.
 *
 * <p>Plain Java, so the host test runs it without the framework.
 */
final class MicrogSignature {
    private MicrogSignature() {}

    /** microG's GmsCore. */
    static final String GMS = "com.google.android.gms";

    /** microG's Companion. */
    static final String VENDING = "com.android.vending";

    /**
     * SHA-256 of microG's signing certificate (DER, lowercase hex), as
     * {@code microg.json} pins it ({@code signer}); sysd checks that the
     * two agree.
     */
    static final String MICROG_SIGNER =
            "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";

    /**
     * Google's public signing certificate for its services (DER, base64):
     * CN=Android, OU=Android, O=Google Inc., L=Mountain View, ST=California,
     * C=US; SHA-256 f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83.
     */
    static final String GOOGLE_CERT = ""
            + "MIIEQzCCAyugAwIBAgIJAMLgh0ZkSjCNMA0GCSqGSIb3DQEBBAUAMHQxCzAJBgNVBAYTAlVTMRMw"
            + "EQYDVQQIEwpDYWxpZm9ybmlhMRYwFAYDVQQHEw1Nb3VudGFpbiBWaWV3MRQwEgYDVQQKEwtHb29n"
            + "bGUgSW5jLjEQMA4GA1UECxMHQW5kcm9pZDEQMA4GA1UEAxMHQW5kcm9pZDAeFw0wODA4MjEyMzEz"
            + "MzRaFw0zNjAxMDcyMzEzMzRaMHQxCzAJBgNVBAYTAlVTMRMwEQYDVQQIEwpDYWxpZm9ybmlhMRYw"
            + "FAYDVQQHEw1Nb3VudGFpbiBWaWV3MRQwEgYDVQQKEwtHb29nbGUgSW5jLjEQMA4GA1UECxMHQW5k"
            + "cm9pZDEQMA4GA1UEAxMHQW5kcm9pZDCCASAwDQYJKoZIhvcNAQEBBQADggENADCCAQgCggEBAKtW"
            + "LgDYO6IIrgqWbxJOKdoR8qtW0I9Y4sypEwPpt1TTcvZApxsdyxMJZ2JORland2qSGT2y5b+3JKke"
            + "dxiLDmpHpDsz2WCbdxgxRczfey5YZnTJ4VZbH0xqWVW/8lGmPav5xVwnIiJS6HXk+BVKZF+JcWjA"
            + "sb/GEuq/eFdpuzSqeYTcfi6idkyugwfYwXFU1+5fZKUaRKYCwkkFQVfcAs1fXA5V+++FGfvjJ/Cx"
            + "URaSxaBvGdGDhfXE28LWuT9ozCl5xw4Yq5OGazvV24mZVSoOO0yZ31j7kYvtwYK6NeADwbSxDdJE"
            + "qO4k//0zOHKrUiGYXtqw/A0LFFtqoZKFjnkCAQOjgdkwgdYwHQYDVR0OBBYEFMd9jMIhF1Ylmn/T"
            + "gt9r45jk14alMIGmBgNVHSMEgZ4wgZuAFMd9jMIhF1Ylmn/Tgt9r45jk14aloXikdjB0MQswCQYD"
            + "VQQGEwJVUzETMBEGA1UECBMKQ2FsaWZvcm5pYTEWMBQGA1UEBxMNTW91bnRhaW4gVmlldzEUMBIG"
            + "A1UEChMLR29vZ2xlIEluYy4xEDAOBgNVBAsTB0FuZHJvaWQxEDAOBgNVBAMTB0FuZHJvaWSCCQDC"
            + "4IdGZEowjTAMBgNVHRMEBTADAQH/MA0GCSqGSIb3DQEBBAUAA4IBAQBt0lLO74UwLDYKqs6Tm8/y"
            + "zKkEu116FmH4rkaymUIE0P9KaMftGlMexFlaYjzmB2OxZyl6euNXEsQH8gjwyxCUKRJNexBiGcCE"
            + "yj6z+a1fuHHvkiaai+KL8W1EyNmgjmyy8AW7P+LLlkR+ho5zEHatRbM/YAnqGcFh5iZBqpknHf1S"
            + "KMXFh4dd239FJ1jWYfbMDMy3NS5CTMQ2XFI1MvcyUTdZPErjQfTbQe3aDQsQcafEQPD+nqActifK"
            + "Z0Np0IS9L9kR/wbNvyz6ENwPiTrjV2KRkEjH78ZMcUQXg0L3BYHJ3lc69Vs5Ddf9uUGGMYldX3Wf"
            + "MBEmh/9iFBDAaTCK";

    /**
     * Whether {@code packageName}, signed by {@code signers} (SHA-256 of
     * each signing certificate, as sysd reports them), is presented with
     * Google's certificate.
     */
    static boolean applies(String packageName, List<String> signers) {
        if (!GMS.equals(packageName) && !VENDING.equals(packageName)) {
            return false;
        }
        return signers != null && signers.size() == 1 && MICROG_SIGNER.equals(signers.get(0));
    }

    /** Google's certificate, DER. */
    static byte[] googleCertificate() {
        return Base64.getDecoder().decode(GOOGLE_CERT);
    }
}
