package org.andruna.credentials.provider;

import android.app.PendingIntent;
import android.app.slice.Slice;
import android.app.slice.SliceSpec;
import android.content.Intent;
import android.credentials.ClearCredentialStateException;
import android.credentials.CreateCredentialException;
import android.credentials.GetCredentialException;
import android.net.Uri;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.os.OutcomeReceiver;
import android.os.Process;
import android.service.credentials.BeginCreateCredentialRequest;
import android.service.credentials.BeginCreateCredentialResponse;
import android.service.credentials.BeginGetCredentialOption;
import android.service.credentials.BeginGetCredentialRequest;
import android.service.credentials.BeginGetCredentialResponse;
import android.service.credentials.ClearCredentialStateRequest;
import android.service.credentials.CredentialEntry;
import android.service.credentials.CredentialProviderService;
import android.util.Log;

import java.util.List;

/**
 * Offers as many entries as the option's data says ("entries"), or does
 * what it says instead ("begin"). Like microG it keeps the asking app in the
 * extras of one pending intent, which each answer updates.
 */
public class ProviderService extends CredentialProviderService {
    static final String TAG = "credentials-provider";
    private static final String HINT = "androidx.credentials.provider.credentialEntry.";

    private final Handler mHandler = new Handler(Looper.getMainLooper());

    String name() {
        return "provider";
    }

    /** What it still owes is lost with it. */
    @Override
    public void onDestroy() {
        mHandler.removeCallbacksAndMessages(null);
        super.onDestroy();
    }

    @Override
    public void onBeginGetCredential(BeginGetCredentialRequest request, CancellationSignal signal,
            OutcomeReceiver<BeginGetCredentialResponse, GetCredentialException> callback) {
        // Not System.exit's log: which package and service was asked.
        String app = request.getCallingAppInfo().getPackageName();
        Log.w(TAG, getPackageName() + " " + name() + " asked by " + app);
        BeginGetCredentialResponse.Builder out = new BeginGetCredentialResponse.Builder();
        for (BeginGetCredentialOption o : request.getBeginGetCredentialOptions()) {
            if (!o.getType().equals("org.andruna.example.TYPE_TOKEN")) {
                Log.w(TAG, "FAILED asked for " + o.getType());
                continue;
            }
            Bundle data = o.getCandidateQueryData();
            switch (data.getString("begin", "")) {
                case "fail":
                    callback.onError(new GetCredentialException("org.andruna.example.TYPE_BEGIN"));
                    return;
                case "die":
                    Process.killProcess(Process.myPid());
                    return;
                case "never":
                    return;
                default:
                    break;
            }
            for (int i = 0; i < data.getInt("entries"); i++) {
                Intent screen = new Intent(this, ScreenActivity.class)
                        .setAction("entry" + i)
                        .putExtra("app", app)
                        .putExtra("nonce", data.getString("nonce"))
                        .putExtra("entry", i);
                PendingIntent intent = PendingIntent.getActivity(this, i, screen,
                        PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
                Slice slice = new Slice.Builder(Uri.EMPTY, new SliceSpec(o.getType(), 1))
                        .addText("account " + i, null, List.of(HINT + "SLICE_HINT_USER_NAME"))
                        .addAction(intent, new Slice.Builder(Uri.EMPTY, null)
                                .addHints(List.of(HINT + "SLICE_HINT_PENDING_INTENT")).build(),
                                null)
                        .build();
                out.addCredentialEntry(new CredentialEntry(o, slice));
            }
        }
        BeginGetCredentialResponse response = out.build();
        // Long enough for another request to come in between.
        mHandler.postDelayed(() -> callback.onResult(response), 100);
    }

    @Override
    public void onBeginCreateCredential(BeginCreateCredentialRequest request,
            CancellationSignal signal,
            OutcomeReceiver<BeginCreateCredentialResponse, CreateCredentialException> callback) {
        callback.onResult(new BeginCreateCredentialResponse());
    }

    @Override
    public void onClearCredentialState(ClearCredentialStateRequest request,
            CancellationSignal signal,
            OutcomeReceiver<Void, ClearCredentialStateException> callback) {
        callback.onResult(null);
    }
}
