package org.andruna.gms;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.GetCredentialResponse;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.OutcomeReceiver;
import android.util.Log;

/**
 * Asks for a Google ID token as the client libraries do (ADR 0282): with the
 * bottom sheet's option, or with the extra "button" with that of the "Sign
 * in with Google" button. Once microG's screen covers this activity it
 * cancels the request, and reports when it is back in front. Says too who
 * answers the older ways to sign in.
 */
public class CredentialActivity extends Activity {
    private static final String LIBRARY = "com.google.android.libraries.identity.googleid.";
    private static final String TYPE = LIBRARY + "TYPE_GOOGLE_ID_TOKEN_CREDENTIAL";
    private final CancellationSignal mSignal = new CancellationSignal();
    private boolean mCovered;

    private static void report(String s) {
        Log.w("GmsTest", "gms: credential " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        PackageManager pm = getPackageManager();
        ResolveInfo old = pm.resolveActivity(
                new Intent("com.google.android.gms.auth.GOOGLE_SIGN_IN")
                        .setPackage("com.google.android.gms"), 0);
        report("older activity " + (old != null ? old.activityInfo.name : "none"));
        ResolveInfo identity = pm.resolveService(
                new Intent("com.google.android.gms.auth.api.identity.service.signin.START")
                        .setPackage("com.google.android.gms"), 0);
        report("older service " + (identity != null ? identity.serviceInfo.name : "none"));

        Bundle b = new Bundle();
        b.putString(LIBRARY + "BUNDLE_KEY_SERVER_CLIENT_ID",
                "1-test.apps.googleusercontent.com");
        b.putString(LIBRARY + "BUNDLE_KEY_NONCE", "nonce");
        if (getIntent().getBooleanExtra("button", true)) {
            b.putString(LIBRARY + "BUNDLE_KEY_GOOGLE_ID_TOKEN_SUBTYPE",
                    LIBRARY + "TYPE_GOOGLE_ID_TOKEN_SIWG_CREDENTIAL");
        }
        getSystemService(CredentialManager.class).getCredential(this,
                new GetCredentialRequest.Builder(new Bundle())
                        .addCredentialOption(
                                new CredentialOption.Builder(TYPE, b, b).build())
                        .build(),
                mSignal, getMainExecutor(),
                new OutcomeReceiver<GetCredentialResponse, GetCredentialException>() {
                    @Override
                    public void onResult(GetCredentialResponse r) {
                        report("a credential");
                    }

                    @Override
                    public void onError(GetCredentialException e) {
                        report("error " + e.getType() + ": " + e.getMessage());
                    }
                });
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (!mCovered) {
            mCovered = true;
            report("covered");
            // Long enough for microG's own screens to open.
            getWindow().getDecorView().postDelayed(mSignal::cancel, 8_000);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (mCovered) {
            report("in front again");
        }
    }
}
