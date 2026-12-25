package org.andruna.credentials.client;

import android.content.Intent;
import android.credentials.CredentialManager;
import android.credentials.CredentialOption;
import android.credentials.GetCredentialException;
import android.credentials.GetCredentialRequest;
import android.credentials.PrepareGetCredentialResponse;
import android.os.Bundle;
import android.os.OutcomeReceiver;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

/** One request after the other. */
public final class MainActivity extends Steps {
    private void step(String name, Ask ask) throws Exception {
        say(name + ": " + ask.send().get(100));
        waitUntil(true);
    }

    private Ask ask() {
        return new Ask(this);
    }

    @Override
    void run() throws Exception {
        step("one", ask().token("n1", 1, "ok"));
        step("again", ask().token("n2", 1, "ok"));
        step("no entry", ask().token("n3", 0, "ok"));
        step("unknown type", ask().token("org.andruna.example.TYPE_OTHER", "n4", 1, "", "ok"));
        step("begin fails", ask().token(Ask.TOKEN, "n5", 1, "fail", "ok"));
        step("begin dies", ask().token(Ask.TOKEN, "n6", 1, "die", "ok"));
        step("after its death", ask().token("n7", 1, "ok"));
        step("screen canceled", ask().token("n8", 1, "cancel"));
        step("screen fails", ask().token("n9", 1, "error"));
        step("screen says nothing", ask().token("n10", 1, "nothing"));
        step("several, second", ask().token("n11", 3, "ok"));
        step("several, closed", ask().token("n12", 3, "ok"));
        step("with a passkey, entry", ask().passkey().token("n13", 1, "ok"));
        step("with a passkey, passkey", ask().passkey().token("n14", 1, "ok"));
        step("with a passkey, no entry", ask().passkey().token("n15", 0, "ok"));

        // The app cancels while the provider's screen is open.
        Ask waits = ask().token("n16", 1, "wait").send();
        waitUntil(false);
        Thread.sleep(2_000);
        waits.cancel();
        waitUntil(true);
        say("canceled by the app: " + waits.get(3));

        // It cancels at once; the provider is not left owing an answer.
        Ask early = ask().token("n21", 1, "ok").send();
        Thread.sleep(50);
        early.cancel();
        say("canceled at once: " + early.get(3));
        step("after that", ask().token("n22", 1, "ok"));

        // One never answers, and the next one does not wait for ever.
        step("begin never", ask().token(Ask.TOKEN, "n23", 1, "never", "ok"));
        step("after that", ask().token("n24", 1, "ok"));

        // A cancel closes the provider's screen, not the app's above it.
        Ask below = ask().token("n25", 1, "wait").send();
        waitUntil(false);
        Thread.sleep(2_000);
        startActivity(new Intent(this, HomeActivity.class));
        Thread.sleep(2_000);
        below.cancel();
        Thread.sleep(2_000);
        say("the app's own screen: " + HomeActivity.close());
        waitUntil(true);

        // Nor that of another request.
        Ask first = ask().token("n26", 1, "wait").send();
        waitUntil(false);
        Ask second = ask().token("n27", 1, "wait").send();
        Thread.sleep(3_000);
        first.cancel();
        say("the other request: " + second.get(3));
        second.cancel();
        waitUntil(true);

        // Two at once.
        Ask a = ask().token("n17", 1, "ok").send();
        Ask b = ask().token("n18", 1, "ok").send();
        say("two at once: " + a.get(100) + ", " + b.get(100));
        waitUntil(true);

        say("prepared: " + prepare(Ask.TOKEN));
        say("prepared, unknown type: " + prepare("org.andruna.example.TYPE_OTHER"));

        step("screen dies", ask().token("n19", 1, "die"));

        // Not seen by the user any more.
        runOnUiThread(() -> moveTaskToBack(true));
        Thread.sleep(15_000);
        say("not visible: " + ask().token("n20", 1, "ok").send().get(100));
    }

    private String prepare(String type) throws Exception {
        CompletableFuture<String> out = new CompletableFuture<>();
        Bundle b = new Bundle();
        getSystemService(CredentialManager.class).prepareGetCredential(
                new GetCredentialRequest.Builder(b)
                        .addCredentialOption(new CredentialOption.Builder(type, b, b).build())
                        .build(),
                null, Runnable::run,
                new OutcomeReceiver<PrepareGetCredentialResponse, GetCredentialException>() {
                    @Override
                    public void onResult(PrepareGetCredentialResponse r) {
                        out.complete("a response");
                    }

                    @Override
                    public void onError(GetCredentialException e) {
                        out.complete(e.getType());
                    }
                });
        return out.get(30, TimeUnit.SECONDS);
    }
}
