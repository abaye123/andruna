package org.andruna.server;

import java.util.List;
import java.util.Map;

/** Host tests of {@link DomainRules}. */
public final class DomainRulesTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static DomainRules.Match<String> match(String pkg, String activity) {
        return new DomainRules.Match<>(activity, pkg);
    }

    public static void main(String[] args) {
        List<String> hosts = List.of("example.com", "*.wild.org");
        check(DomainRules.covers(hosts, "example.com"), "the host");
        check(DomainRules.covers(hosts, "EXAMPLE.com"), "in capitals");
        check(!DomainRules.covers(hosts, "www.example.com"), "no subdomain without a wildcard");
        check(DomainRules.covers(hosts, "wild.org"), "a wildcard's own domain");
        check(DomainRules.covers(hosts, "a.b.wild.org"), "below a wildcard");
        check(!DomainRules.covers(hosts, "badwild.org"), "another domain that ends alike");
        check(!DomainRules.covers(hosts, ""), "no host");
        check(!DomainRules.covers(hosts, null), "null");
        check(!DomainRules.covers(List.of(), "example.com"), "nothing verified");

        Map<String, DomainRules.Links> links = Map.of(
                "a", new DomainRules.Links(true, 10, List.of("example.com")),
                "b", new DomainRules.Links(true, 20, List.of("example.com")),
                "off", new DomainRules.Links(false, 30, List.of("example.com")),
                "none", new DomainRules.Links(true, 40, List.of()));
        // Nobody, unverified, turned off, and one sysd said nothing about.
        check(DomainRules.choose(List.<DomainRules.Match<String>>of(), "example.com",
                links::get) == null, "nobody");
        check(DomainRules.choose(List.of(match("none", "1"), match("off", "2"),
                match("unknown", "3")), "example.com", links::get) == null, "not approved");
        // One app: its last activity.
        check("2".equals(DomainRules.choose(List.of(match("a", "1"), match("a", "2")),
                "example.com", links::get)), "the last declared");
        // Several: the one installed last, whatever the order.
        check("b2".equals(DomainRules.choose(List.of(match("a", "a1"), match("b", "b1"),
                match("b", "b2"), match("off", "o")), "example.com", links::get)), "b last");
        check("b1".equals(DomainRules.choose(List.of(match("b", "b1"), match("a", "a1")),
                "example.com", links::get)), "b first");
        check(DomainRules.choose(List.of(match("a", "1")), "example.org", links::get) == null,
                "another host");
        System.out.println("DomainRulesTest ok");
    }
}
