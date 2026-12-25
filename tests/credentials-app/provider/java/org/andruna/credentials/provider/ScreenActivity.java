package org.andruna.credentials.provider;

import android.app.Activity;
import android.content.Intent;
import android.credentials.Credential;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialResponse;
import android.os.Bundle;
import android.os.Process;
import android.service.credentials.CredentialProviderService;
import android.service.credentials.GetCredentialRequest;
import android.util.Log;

/** The provider's screen: does at once what the option's data says ("act"). */
public final class ScreenActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        GetCredentialRequest r = getIntent().getParcelableExtra(
                CredentialProviderService.EXTRA_GET_CREDENTIAL_REQUEST,
                GetCredentialRequest.class);
        CredentialOption o = r.getCredentialOptions().get(0);
        String act = o.getCredentialRetrievalData().getString("act", "ok");
        Log.w(ProviderService.TAG, "screen " + act);
        Intent result = new Intent();
        switch (act) {
            case "ok": {
                Bundle data = new Bundle();
                // Of the pending intent, as microG takes it.
                data.putString("app", getIntent().getStringExtra("app"));
                data.putString("nonce", getIntent().getStringExtra("nonce"));
                data.putInt("entry", getIntent().getIntExtra("entry", -1));
                // Of the request.
                data.putString("called", r.getCallingAppInfo().getPackageName());
                data.putInt("certificate", r.getCallingAppInfo().getSigningInfo()
                        .getApkContentsSigners()[0].hashCode());
                result.putExtra(CredentialProviderService.EXTRA_GET_CREDENTIAL_RESPONSE,
                        new GetCredentialResponse(new Credential(o.getType(), data)));
                break;
            }
            case "error":
                result.putExtra(CredentialProviderService.EXTRA_GET_CREDENTIAL_EXCEPTION,
                        new GetCredentialException("org.andruna.example.TYPE_SCREEN", "no"));
                break;
            case "nothing":
                break;
            case "cancel":
                finish();
                return;
            case "die":
                Process.killProcess(Process.myPid());
                return;
            default:
                // "wait"
                return;
        }
        setResult(RESULT_OK, result);
        finish();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        Log.w(ProviderService.TAG, "screen gone");
    }
}
