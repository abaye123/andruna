package org.andruna.server;

/** Host test of ServiceNames. */
public final class ServiceNamesTest {
    public static void main(String[] args) {
        check(ServiceNames.record("a.b/c.D", null).equals("a.b/c.D"), "no instance");
        check(ServiceNames.record("a.b/c.D", "one").equals("a.b/c.D:one"), "an instance");
        String first = ServiceNames.process("a.b:x", "c.D", null);
        String one = ServiceNames.process("a.b:x", "c.D", "one");
        check(first.equals("a.b:x:c.D"), first);
        check(one.equals("a.b:x:c.D:one"), one);
        check(ServiceNames.isProcess(first, first), "its own");
        check(ServiceNames.isProcess(first, one), "an instance's");
        for (String other : new String[] {"a.b", "a.b:x", "a.b:x:c.Da", "a.b:x:c", one + ":y"}) {
            check(!ServiceNames.isProcess(first, other), other);
        }
        ServiceNames.checkInstance(null);
        ServiceNames.checkInstance("A_z.09");
        for (String bad : new String[] {"", "a b", "a:b", "a/b", "\u05d0"}) {
            try {
                ServiceNames.checkInstance(bad);
            } catch (IllegalArgumentException e) {
                continue;
            }
            throw new AssertionError("takes " + bad);
        }
        System.out.println("ServiceNamesTest passed");
    }

    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }
}
