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
        // Android 14's prerequisites of a location foreground service.
        final String fgs = "android.permission.FOREGROUND_SERVICE_LOCATION";
        final String coarse = "android.permission.ACCESS_COARSE_LOCATION";
        final String fine = "android.permission.ACCESS_FINE_LOCATION";
        java.util.Set<String> held = new java.util.HashSet<>();
        java.util.function.Predicate<String> holds = held::contains;
        check(ServiceRules.foregroundTypeDenial(8, 34, "a", holds, true).contains(fgs),
                "location without any permission");
        held.add(fgs);
        check(ServiceRules.foregroundTypeDenial(8, 34, "a", holds, true).contains(fine),
                "location without a location permission");
        held.add(coarse);
        check(ServiceRules.foregroundTypeDenial(8, 34, "a", holds, true) == null,
                "approximate location is enough");
        held.clear();
        held.add(coarse);
        held.add(fine);
        check(ServiceRules.foregroundTypeDenial(8 | 2, 36, "a", holds, true) != null,
                "location among other types still needs its own permission");
        check(ServiceRules.foregroundTypeDenial(8, 33, "a", holds, true) == null,
                "not before target SDK 34");
        check(ServiceRules.foregroundTypeDenial(2, 36, "a", holds, true) == null,
                "other types are not checked here");
        // Used only while the app is in use, so started then; the location
        // also when the user allowed it all the time.
        held.add(fgs);
        check(ServiceRules.foregroundTypeDenial(8, 34, "a", holds, false) != null,
                "location, started in the background");
        held.add("android.permission.ACCESS_BACKGROUND_LOCATION");
        check(ServiceRules.foregroundTypeDenial(8, 34, "a", holds, false) == null,
                "location all the time, started in the background");
        String[][] types = {{"128", "MICROPHONE", "RECORD_AUDIO"}, {"64", "CAMERA", "CAMERA"}};
        for (String[] t : types) {
            int type = Integer.parseInt(t[0]);
            held.clear();
            held.add("android.permission." + t[2]);
            check(ServiceRules.foregroundTypeDenial(type, 34, "a", holds, true)
                    .contains("FOREGROUND_SERVICE_" + t[1]), t[1] + " without its own permission");
            held.add("android.permission.FOREGROUND_SERVICE_" + t[1]);
            check(ServiceRules.foregroundTypeDenial(type, 34, "a", holds, true) == null,
                    t[1] + " started in use");
            check(ServiceRules.foregroundTypeDenial(type, 34, "a", holds, false) != null,
                    t[1] + " started in the background");
            check(ServiceRules.foregroundTypeDenial(type, 33, "a", holds, false) == null,
                    t[1] + " before target SDK 34");
            held.remove("android.permission." + t[2]);
            check(ServiceRules.foregroundTypeDenial(type, 34, "a", holds, true) != null,
                    t[1] + " that the user refused");
        }
        System.out.println("ServiceRulesTest: ok");
    }
}
