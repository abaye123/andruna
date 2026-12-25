package org.andruna.credentials.client;

import android.app.Activity;
import android.content.pm.PackageManager;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.GetCredentialResponse;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.OutcomeReceiver;
import android.util.Log;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

/** One request, its answer as text. */
final class Ask {
    static final String TAG = "credentials-client";
    static final String TOKEN = "org.andruna.example.TYPE_TOKEN";
    private static final String PASSKEY = "androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL";

    final CompletableFuture<String> answer = new CompletableFuture<>();
    private final Activity mActivity;
    private final CancellationSignal mSignal = new CancellationSignal();
    private final GetCredentialRequest.Builder mRequest =
            new GetCredentialRequest.Builder(new Bundle());

    Ask(Activity activity) {
        mActivity = activity;
    }

    /** An option of the provider's type, or of {@code type}. */
    Ask token(String type, String nonce, int entries, String begin, String act) {
        Bundle b = new Bundle();
        b.putString("nonce", nonce);
        b.putInt("entries", entries);
        b.putString("begin", begin);
        b.putString("act", act);
        mRequest.addCredentialOption(new CredentialOption.Builder(type, b, b).build());
        return this;
    }

    Ask token(String nonce, int entries, String act) {
        return token(TOKEN, nonce, entries, "", act);
    }

    /** One that sysd refuses before it asks the network or Windows: no domain name. */
    Ask passkey() {
        Bundle b = new Bundle();
        b.putString("androidx.credentials.BUNDLE_KEY_REQUEST_JSON",
                "{\"challenge\":\"AAAA\",\"rpId\":\"localhost\"}");
        mRequest.addCredentialOption(new CredentialOption.Builder(PASSKEY, b, b).build());
        return this;
    }

    Ask send() {
        mActivity.getSystemService(CredentialManager.class).getCredential(mActivity,
                mRequest.build(), mSignal, Runnable::run,
                new OutcomeReceiver<GetCredentialResponse, GetCredentialException>() {
                    @Override
                    public void onResult(GetCredentialResponse r) {
                        answered(describe(r.getCredential().getData()));
                    }

                    @Override
                    public void onError(GetCredentialException e) {
                        answered(e.getType());
                    }
                });
        return this;
    }

    private void answered(String text) {
        if (!answer.complete(text)) {
            Log.w(TAG, "FAILED a second answer: " + text);
        }
    }

    void cancel() {
        mSignal.cancel();
    }

    String describe(Bundle b) {
        String me = mActivity.getPackageName();
        int own;
        try {
            own = mActivity.getPackageManager().getPackageInfo(me,
                    PackageManager.GET_SIGNING_CERTIFICATES).signingInfo
                    .getApkContentsSigners()[0].hashCode();
        } catch (PackageManager.NameNotFoundException e) {
            return "no package info";
        }
        boolean mine = me.equals(b.getString("app")) && me.equals(b.getString("called"))
                && own == b.getInt("certificate");
        return (mine ? "token " : "ANOTHER APP'S TOKEN ") + b.getString("nonce") + " "
                + b.getInt("entry");
    }

    /** The answer, or "none" after {@code seconds}. */
    String get(int seconds) throws Exception {
        try {
            return answer.get(seconds, TimeUnit.SECONDS);
        } catch (TimeoutException e) {
            return "none";
        }
    }
}
