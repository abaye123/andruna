package org.andruna.hello;

import android.app.Activity;
import android.app.KeyguardManager;
import android.content.Intent;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.util.Log;

import java.security.Signature;

import javax.crypto.Cipher;
import javax.crypto.Mac;

/**
 * Windows Hello answered by a person at the PC
 * (crates/andruna-sysd/tests/hello_app.rs with ANDRUNA_HELLO_HUMAN=1): three
 * BiometricPrompts with a CryptoObject (a Cipher, a Signature, a Mac of
 * keys for every use), each unlocking its operation; the key with a 30 s
 * timeout usable after them; and KeyguardManager's
 * createConfirmDeviceCredentialIntent. The person verifies each Windows
 * Hello dialog. Reports "hello: ..." lines.
 */
public class PersonActivity extends Activity {
    private static final int CONFIRM = 7;
    private static final byte[] DATA = "Andruna Windows Hello test".getBytes();

    private interface Step {
        void run(BiometricPrompt.AuthenticationResult result) throws Exception;
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            Keys.generate();
            Keys.report("person keys made");
            prompt("Unlock the cipher", new BiometricPrompt.CryptoObject(
                    Keys.cipher(Keys.CIPHER)), r -> {
                        Cipher c = r.getCryptoObject().getCipher();
                        Keys.report("cipher ok " + c.doFinal(DATA).length);
                        signature();
                    });
        } catch (Throwable e) {
            fail(e);
        }
    }

    private void signature() throws Exception {
        prompt("Unlock the signature", new BiometricPrompt.CryptoObject(Keys.signature()), r -> {
            Signature s = r.getCryptoObject().getSignature();
            s.update(DATA);
            Keys.report("signature ok verified=" + Keys.verifies(DATA, s.sign()));
            mac();
        });
    }

    private void mac() throws Exception {
        prompt("Unlock the MAC", new BiometricPrompt.CryptoObject(Keys.mac()), r -> {
            Mac m = r.getCryptoObject().getMac();
            Keys.report("mac ok " + m.doFinal(DATA).length);
            // A verification happened within 30 s: the timed key is usable.
            Keys.report("timed ok " + Keys.cipher(Keys.TIMED).doFinal(DATA).length);
            confirm();
        });
    }

    private void confirm() {
        KeyguardManager km = getSystemService(KeyguardManager.class);
        Intent i = km.createConfirmDeviceCredentialIntent("Andruna test",
                "Confirm with Windows Hello");
        Keys.report("confirm intent " + (i != null));
        if (i == null) {
            Keys.report("done");
            finish();
            return;
        }
        startActivityForResult(i, CONFIRM);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode != CONFIRM) {
            return;
        }
        Keys.report("confirm result " + resultCode);
        Keys.report("done");
        finish();
    }

    private void prompt(String title, BiometricPrompt.CryptoObject crypto, Step next) {
        BiometricPrompt p = new BiometricPrompt.Builder(this)
                .setTitle(title)
                .setDescription("Andruna test: verify with Windows Hello")
                .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG
                        | BiometricManager.Authenticators.DEVICE_CREDENTIAL)
                .build();
        p.authenticate(crypto, new CancellationSignal(), getMainExecutor(),
                new BiometricPrompt.AuthenticationCallback() {
                    @Override
                    public void onAuthenticationError(int code, CharSequence message) {
                        Keys.report("failed: " + title + " error " + code + " " + message);
                        finish();
                    }

                    @Override
                    public void onAuthenticationSucceeded(
                            BiometricPrompt.AuthenticationResult result) {
                        Keys.report(title + " succeeded type "
                                + result.getAuthenticationType());
                        try {
                            next.run(result);
                        } catch (Throwable e) {
                            fail(e);
                        }
                    }
                });
    }

    private void fail(Throwable e) {
        Log.w(Keys.TAG, "hello: failed " + e, e);
        finish();
    }
}
