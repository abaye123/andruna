package org.andruna.hello;

import android.app.Activity;
import android.credentials.CreateCredentialException;
import android.credentials.CreateCredentialRequest;
import android.credentials.CreateCredentialResponse;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.GetCredentialResponse;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.os.OutcomeReceiver;
import android.util.Base64;
import android.util.Log;

import java.security.SecureRandom;

import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Passkeys through Credential Manager (ADR 0177), as androidx.credentials
 * sends them, against test relying parties whose asset links the test
 * gives sysd (crates/andruna-sysd/tests/hello_app.rs); no site is ever
 * asked. Without a person: a relying party that does not name the app is
 * refused (SecurityError) before Windows; for the one that does, Windows'
 * dialog shows over this window and the app cancels it (AbortError). With
 * {@link PersonPasskeyActivity} a person answers: a passkey is made, then used.
 * Reports "hello: ..." lines.
 */
public class PasskeyActivity extends Activity {
    static final String TYPE = "androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL";
    static final String KEY_REQUEST = "androidx.credentials.BUNDLE_KEY_REQUEST_JSON";
    static final String KEY_REGISTRATION =
            "androidx.credentials.BUNDLE_KEY_REGISTRATION_RESPONSE_JSON";
    static final String KEY_AUTHENTICATION =
            "androidx.credentials.BUNDLE_KEY_AUTHENTICATION_RESPONSE_JSON";
    /** The test relying party the test links to this app. */
    static final String RP = "passkeys.andruna.test";
    /** One it does not. */
    static final String UNLINKED = "unlinked.andruna.test";

    private CredentialManager mCm;
    private boolean mPerson;

    private static String b64(byte[] b) {
        return Base64.encodeToString(b, Base64.URL_SAFE | Base64.NO_PADDING | Base64.NO_WRAP);
    }

    private static byte[] random(int n) {
        byte[] b = new byte[n];
        new SecureRandom().nextBytes(b);
        return b;
    }

    static String createJson(String rp) throws Exception {
        JSONObject o = new JSONObject();
        o.put("challenge", b64(random(32)));
        o.put("rp", new JSONObject().put("id", rp).put("name", "Andruna test"));
        o.put("user", new JSONObject().put("id", b64(random(16)))
                .put("name", "andruna-test").put("displayName", "Andruna test"));
        o.put("pubKeyCredParams", new JSONArray()
                .put(new JSONObject().put("type", "public-key").put("alg", -7))
                .put(new JSONObject().put("type", "public-key").put("alg", -257)));
        o.put("timeout", 120000);
        o.put("attestation", "none");
        o.put("authenticatorSelection", new JSONObject()
                .put("authenticatorAttachment", "platform")
                .put("residentKey", "required").put("userVerification", "required"));
        return o.toString();
    }

    static String getJson(String rp, String credentialId) throws Exception {
        JSONObject o = new JSONObject();
        o.put("challenge", b64(random(32)));
        o.put("rpId", rp);
        o.put("timeout", 120000);
        o.put("userVerification", "required");
        JSONArray allow = new JSONArray();
        if (credentialId != null) {
            allow.put(new JSONObject().put("type", "public-key").put("id", credentialId));
        }
        o.put("allowCredentials", allow);
        return o.toString();
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mPerson = this instanceof PersonPasskeyActivity;
        mCm = getSystemService(CredentialManager.class);
        Keys.report("passkey service " + (mCm != null));
        if (mCm == null) {
            done();
            return;
        }
        try {
            create(UNLINKED, null);
        } catch (Throwable e) {
            fail(e);
        }
    }

    private void create(String rp, CancellationSignal cancel) throws Exception {
        Bundle data = new Bundle();
        data.putString(KEY_REQUEST, createJson(rp));
        CreateCredentialRequest req = new CreateCredentialRequest.Builder(TYPE, data, data)
                .setAlwaysSendAppInfoToProvider(true).build();
        mCm.createCredential(this, req, cancel != null ? cancel : new CancellationSignal(),
                getMainExecutor(),
                new OutcomeReceiver<CreateCredentialResponse, CreateCredentialException>() {
                    @Override
                    public void onResult(CreateCredentialResponse r) {
                        created(rp, r);
                    }

                    @Override
                    public void onError(CreateCredentialException e) {
                        createFailed(rp, e);
                    }
                });
    }

    private void createFailed(String rp, CreateCredentialException e) {
        Keys.report("create " + (rp.equals(RP) ? "linked" : "unlinked") + " error "
                + e.getType());
        try {
            if (rp.equals(UNLINKED)) {
                // The linked one: with a person it is answered, else the
                // app cancels Windows' dialog after it showed.
                CancellationSignal cancel = new CancellationSignal();
                create(RP, cancel);
                Keys.report("create linked asked");
                if (!mPerson) {
                    new Handler(Looper.getMainLooper()).postDelayed(cancel::cancel, 3000);
                }
                return;
            }
        } catch (Throwable t) {
            fail(t);
            return;
        }
        done();
    }

    private void created(String rp, CreateCredentialResponse r) {
        try {
            JSONObject reg = new JSONObject(r.getData().getString(KEY_REGISTRATION));
            JSONObject resp = reg.getJSONObject("response");
            JSONObject client = new JSONObject(new String(Base64.decode(
                    resp.getString("clientDataJSON"), Base64.URL_SAFE), "UTF-8"));
            Keys.report("created " + rp + " alg " + resp.optInt("publicKeyAlgorithm")
                    + " attachment " + reg.optString("authenticatorAttachment")
                    + " origin " + client.getString("origin").startsWith("android:apk-key-hash:")
                    + " package " + client.getString("androidPackageName"));
            get(reg.getString("id"));
        } catch (Throwable t) {
            fail(t);
        }
    }

    private void get(String id) throws Exception {
        Bundle data = new Bundle();
        data.putString(KEY_REQUEST, getJson(RP, id));
        GetCredentialRequest req = new GetCredentialRequest.Builder(new Bundle())
                .addCredentialOption(new CredentialOption.Builder(TYPE, data, data).build())
                .build();
        mCm.getCredential(this, req, new CancellationSignal(), getMainExecutor(),
                new OutcomeReceiver<GetCredentialResponse, GetCredentialException>() {
                    @Override
                    public void onResult(GetCredentialResponse r) {
                        try {
                            JSONObject a = new JSONObject(r.getCredential().getData()
                                    .getString(KEY_AUTHENTICATION));
                            Keys.report("signed in same id " + a.getString("id").equals(id)
                                    + " signature " + !a.getJSONObject("response")
                                            .getString("signature").isEmpty());
                        } catch (Throwable t) {
                            fail(t);
                            return;
                        }
                        done();
                    }

                    @Override
                    public void onError(GetCredentialException e) {
                        Keys.report("get error " + e.getType());
                        done();
                    }
                });
    }

    private void done() {
        Keys.report("done");
        finish();
    }

    private void fail(Throwable e) {
        Log.w(Keys.TAG, "hello: failed " + e, e);
        finish();
    }

}
