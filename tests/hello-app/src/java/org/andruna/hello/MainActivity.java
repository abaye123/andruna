package org.andruna.hello;

import android.app.Activity;
import android.app.KeyguardManager;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import javax.crypto.Cipher;

/**
 * Windows Hello as an app sees it, up to Windows Hello's answer (no person
 * needed; crates/andruna-sysd/tests/hello_app.rs): the keyguard's state,
 * keys that need the user's authentication, their refusal before a
 * verification, and a BiometricPrompt with a CryptoObject that the app
 * cancels after its dialog showed. Reports "hello: ..." lines.
 */
public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            run();
        } catch (Throwable e) {
            Log.w(Keys.TAG, "hello: failed " + e, e);
            finish();
        }
    }

    private void run() throws Exception {
        KeyguardManager km = getSystemService(KeyguardManager.class);
        boolean secure = km.isDeviceSecure();
        Keys.report("keyguard secure=" + secure + " keyguardSecure=" + km.isKeyguardSecure());
        BiometricManager bm = getSystemService(BiometricManager.class);
        Keys.report("can strong_or_credential=" + bm.canAuthenticate(
                BiometricManager.Authenticators.BIOMETRIC_STRONG
                        | BiometricManager.Authenticators.DEVICE_CREDENTIAL));
        if (!secure) {
            // Without a Windows Hello PIN no key can need the user.
            try {
                Keys.generate();
                Keys.report("failed: keys made without a device credential");
            } catch (Exception e) {
                Keys.report("no credential, generation refused " + Keys.name(e));
            }
            Keys.report("done");
            finish();
            return;
        }
        Keys.generate();
        Keys.report("keys made");
        // A key for 30 s after a verification: refused before one (this
        // app's first run in the test's sysd).
        try {
            Keys.cipher(Keys.TIMED);
            Keys.report("timed usable");
        } catch (Exception e) {
            Keys.report("timed refused " + Keys.name(e));
        }
        // A key for every use: its operation starts, but runs only after
        // a verification for its challenge.
        try {
            Keys.cipher(Keys.CIPHER).doFinal(new byte[16]);
            Keys.report("failed: cipher ran without a verification");
        } catch (Exception e) {
            Keys.report("cipher before prompt refused " + Keys.name(e));
        }
        try {
            java.security.Signature s = Keys.signature();
            s.update(new byte[] {1});
            s.sign();
            Keys.report("failed: signature ran without a verification");
        } catch (Exception e) {
            Keys.report("signature before prompt refused " + Keys.name(e));
        }
        try {
            Keys.mac().doFinal(new byte[] {1});
            Keys.report("failed: mac ran without a verification");
        } catch (Exception e) {
            Keys.report("mac before prompt refused " + Keys.name(e));
        }
        // The prompt with a CryptoObject: Windows Hello's dialog shows over
        // this window; the app cancels it.
        Cipher cipher = Keys.cipher(Keys.CIPHER);
        BiometricPrompt prompt = new BiometricPrompt.Builder(this)
                .setTitle("Andruna test")
                .setDescription("This dialog closes by itself")
                .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG
                        | BiometricManager.Authenticators.DEVICE_CREDENTIAL)
                .build();
        CancellationSignal cancel = new CancellationSignal();
        prompt.authenticate(new BiometricPrompt.CryptoObject(cipher), cancel, getMainExecutor(),
                new BiometricPrompt.AuthenticationCallback() {
                    @Override
                    public void onAuthenticationError(int code, CharSequence message) {
                        Keys.report("prompt canceled by app " + code);
                        Keys.report("done");
                        finish();
                    }

                    @Override
                    public void onAuthenticationSucceeded(
                            BiometricPrompt.AuthenticationResult result) {
                        Keys.report("failed: prompt succeeded without a person");
                        finish();
                    }
                });
        Keys.report("prompt shown");
        new Handler(Looper.getMainLooper()).postDelayed(cancel::cancel, 3000);
    }
}
