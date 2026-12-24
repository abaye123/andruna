package org.andruna.server;

/** Host test of ProviderPlace. */
public final class ProviderPlaceTest {
    private static void same(boolean got, boolean want, String what) {
        if (got != want) {
            throw new AssertionError(what + ": " + got + ", expected " + want);
        }
    }

    public static void main(String[] args) {
        ProcessKey main = new ProcessKey("a.b", "a.b");
        ProcessKey remote = new ProcessKey("a.b", "a.b:remote");
        ProcessKey other = new ProcessKey("c.d", "c.d");
        same(ProviderPlace.runsIn(main, false, main), true, "the main process's own");
        same(ProviderPlace.runsIn(remote, false, remote), true, "the remote process's own");
        same(ProviderPlace.runsIn(remote, false, main), false, "a second copy in the main one");
        same(ProviderPlace.runsIn(main, false, remote), false, "a second copy in the remote one");
        same(ProviderPlace.runsIn(main, true, remote), true, "one for each process");
        same(ProviderPlace.runsIn(main, true, main), true, "one for each process, the main one");
        same(ProviderPlace.runsIn(main, true, other), false, "another app gets no copy");
        // Two packages can name a process alike.
        same(ProviderPlace.runsIn(new ProcessKey("a.b", "x.y"), false, new ProcessKey("c.d", "x.y")),
                false, "another app's process of the same name");
        System.out.println("ProviderPlaceTest: ok");
    }
}
