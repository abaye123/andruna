package org.andruna.server;

/** Host test of ServiceRules: who may start, bind or stop a service. */
public final class ServiceRulesTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    public static void main(String[] args) {
        final int app = 10_001;
        final int other = 10_002;
        final String perm = "org.example.permission.BIND";
        // The service's own uid, whatever the service says.
        check(ServiceRules.check(app, app, false, perm, false) == ServiceRules.Access.ALLOWED,
                "own uid");
        // The system.
        check(ServiceRules.check(1000, app, false, perm, false) == ServiceRules.Access.ALLOWED,
                "system");
        check(ServiceRules.check(0, app, false, null, false) == ServiceRules.Access.ALLOWED,
                "root");
        // Another app: exported, with the permission when one is required.
        check(ServiceRules.check(other, app, false, null, false)
                == ServiceRules.Access.NOT_EXPORTED, "not exported");
        check(ServiceRules.check(other, app, true, null, false) == ServiceRules.Access.ALLOWED,
                "exported, no permission");
        check(ServiceRules.check(other, app, true, perm, false)
                == ServiceRules.Access.PERMISSION, "permission missing");
        check(ServiceRules.check(other, app, true, perm, true) == ServiceRules.Access.ALLOWED,
                "permission held");
        // Messages.
        check(ServiceRules.denial(ServiceRules.Access.ALLOWED, "a/.S", perm, other) == null,
                "no message when allowed");
        check(ServiceRules.denial(ServiceRules.Access.NOT_EXPORTED, "a/.S", null, other)
                .contains("not exported"), "not exported message");
        check(ServiceRules.denial(ServiceRules.Access.PERMISSION, "a/.S", perm, other)
                .contains(perm), "permission message");
        // The type of a foreground service: music (2), location (8).
        check(ServiceRules.foregroundType(2, 10) == 2, "one of the declared types");
        check(ServiceRules.foregroundType(-1, 10) == 10, "all the declared types");
        check(ServiceRules.foregroundType(0, 10) == 0, "no type");
        check(ServiceRules.foregroundType(3, 10) == ServiceRules.BAD_TYPE, "not declared");
        System.out.println("ServiceRulesTest: ok");
    }
}
