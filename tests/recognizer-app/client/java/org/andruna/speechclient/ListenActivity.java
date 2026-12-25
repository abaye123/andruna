package org.andruna.speechclient;

/** A screen above another that listens; it stays open whatever it is told. */
public final class ListenActivity extends Steps {
    @Override
    void run() throws Exception {
        say("screen: " + new Ear().create(null, true).start("ok").next(3));
    }
}
