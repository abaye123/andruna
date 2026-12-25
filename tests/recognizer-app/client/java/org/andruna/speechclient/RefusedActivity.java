package org.andruna.speechclient;

/** One of the two may not record. */
public final class RefusedActivity extends Steps {
    @Override
    void run() throws Exception {
        say("refused: " + new Ear().create(null, true).start("ok").next(60));
    }
}
