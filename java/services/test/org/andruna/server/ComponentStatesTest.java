package org.andruna.server;

import java.io.File;
import java.nio.file.Files;
import java.util.Set;

/**
 * Host test of {@link ComponentStates}: states per user, component and
 * whole package, several set at once, DEFAULT restoring the manifest's state, the file surviving a restart,
 * uninstall forgetting the package. Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class ComponentStatesTest {
    private static int sFailures;

    private static void check(boolean ok, String what) {
        if (!ok) {
            sFailures++;
            System.out.println("FAIL " + what);
        }
    }

    /** Has the writer bring the files up to date. */
    private static void written() {
        check(StateWriter.SYSTEM.flush(30_000), "written");
    }

    public static void main(String[] args) throws Exception {
        // The directory the build gives (in its output), else a new temporary one.
        File dir = args.length > 0 ? new File(args[0])
                : Files.createTempDirectory("component-states").toFile();
        File file = new File(dir, "system/component-states.txt");
        ComponentStates s = new ComponentStates(file);
        check(s.get(0, "a.b", "a.b.Main") == ComponentStates.DEFAULT, "unset is DEFAULT");
        check(s.set(0, "a.b", "a.b.Main", ComponentStates.DISABLED), "disable changes");
        check(!s.set(0, "a.b", "a.b.Main", ComponentStates.DISABLED), "same state again");
        check(s.set(0, "a.b", "a.b.Alias", ComponentStates.ENABLED), "enable changes");
        check(s.set(0, "a.bc", "a.bc.Main", ComponentStates.DISABLED), "other package");
        check(s.set(10, "a.b", "a.b.Main", ComponentStates.ENABLED), "other user");
        check(s.get(0, "a.b", "a.b.Main") == ComponentStates.DISABLED, "disabled kept");
        check(s.get(10, "a.b", "a.b.Main") == ComponentStates.ENABLED, "per user");
        check(s.classes(0, "a.b", ComponentStates.DISABLED).equals(Set.of("a.b.Main")),
                "disabled classes");
        check(s.classes(0, "a.b", ComponentStates.ENABLED).equals(Set.of("a.b.Alias")),
                "enabled classes");
        boolean threw = false;
        try {
            s.set(0, "a.b", "a.b.Main", 3);
        } catch (IllegalArgumentException e) {
            threw = true;
        }
        check(threw, "DISABLED_USER is not a component state");

        written();
        ComponentStates again = new ComponentStates(file);
        check(again.get(0, "a.b", "a.b.Main") == ComponentStates.DISABLED, "read back disabled");
        check(again.get(0, "a.b", "a.b.Alias") == ComponentStates.ENABLED, "read back enabled");
        check(again.get(10, "a.b", "a.b.Main") == ComponentStates.ENABLED, "read back user 10");

        check(again.set(0, "a.b", "a.b.Main", ComponentStates.DEFAULT), "restore default");
        check(again.get(0, "a.b", "a.b.Main") == ComponentStates.DEFAULT, "default after restore");
        check(again.forgetPackage("a.b") == 2, "uninstall drops both users' states of a.b");
        check(again.get(0, "a.bc", "a.bc.Main") == ComponentStates.DISABLED,
                "a package whose name starts the same stays");
        written();
        ComponentStates third = new ComponentStates(file);
        check(third.get(0, "a.b", "a.b.Alias") == ComponentStates.DEFAULT, "forgotten on disk");

        // sysd reads the file when it hears of a change.
        third.set(0, "a.b", "a.b.Told", ComponentStates.ENABLED);
        java.util.concurrent.CompletableFuture<String> told =
                new java.util.concurrent.CompletableFuture<>();
        third.whenKept(() -> {
            try {
                told.complete(Files.readString(file.toPath()));
            } catch (java.io.IOException e) {
                told.completeExceptionally(e);
            }
        });
        check(told.get(30, java.util.concurrent.TimeUnit.SECONDS).contains("a.b.Told"),
                "told once the file has it");
        third.set(0, "a.b", "a.b.Told", ComponentStates.DEFAULT);

        // Several at once, with the package's own state.
        ComponentStates.Change whole =
                new ComponentStates.Change("a.b", null, ComponentStates.DISABLED_USER);
        ComponentStates.Change alias =
                new ComponentStates.Change("a.b", "a.b.Alias", ComponentStates.ENABLED);
        ComponentStates.Change same =
                new ComponentStates.Change("a.bc", "a.bc.Main", ComponentStates.DISABLED);
        check(third.setAll(0, java.util.List.of(whole, alias, same))
                .equals(Set.of(whole, alias)), "setAll answers what changed");
        check(third.getPackage(0, "a.b") == ComponentStates.DISABLED_USER, "package state");
        check(third.getPackage(0, "a.bc") == ComponentStates.DEFAULT, "other package's state");
        check(third.classes(0, "a.b", ComponentStates.ENABLED).equals(Set.of("a.b.Alias")),
                "components beside a package state");
        threw = false;
        try {
            third.setAll(0, java.util.List.of(
                    new ComponentStates.Change("a.b", null, ComponentStates.DISABLED),
                    new ComponentStates.Change("a.b", "a.b.Main", 4)));
        } catch (IllegalArgumentException e) {
            threw = true;
        }
        check(threw && third.getPackage(0, "a.b") == ComponentStates.DISABLED_USER,
                "nothing is set when one state is wrong");
        written();
        ComponentStates fourth = new ComponentStates(file);
        check(fourth.getPackage(0, "a.b") == ComponentStates.DISABLED_USER,
                "package state read back");
        fourth.setAll(0, java.util.List.of(
                new ComponentStates.Change("a.b", null, ComponentStates.DISABLED)));
        check(fourth.classes(0, "a.b", ComponentStates.DISABLED).isEmpty(),
                "a disabled package is not a disabled class");
        check(fourth.forgetPackage("a.b") == 2, "both states of the package");
        written();
        check(new ComponentStates(file).getPackage(0, "a.b") == ComponentStates.DEFAULT,
                "uninstall forgets the package's state");
        check(third.get(0, "a.bc", "a.bc.Main") == ComponentStates.DISABLED, "kept on disk");
        written();
        check(!new File(file.getPath() + ".new").exists(), "no temporary file left");

        written();
        Files.writeString(file.toPath(), "something else\n0 x y 2\n");
        written();
        check(new ComponentStates(file).get(0, "x", "y") == ComponentStates.DEFAULT,
                "a file without the header is ignored");
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("ComponentStatesTest: ok");
    }
}
