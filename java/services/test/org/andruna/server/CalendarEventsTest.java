package org.andruna.server;

import java.time.Instant;
import java.time.ZoneId;

/** Host test of {@link CalendarEvents}. */
public final class CalendarEventsTest {
    private static int sChecks;
    private static int sFailures;

    private static void check(String want, String got) {
        sChecks++;
        if (!want.equals(got)) {
            sFailures++;
            System.err.println("want " + want + "\n got " + got);
        }
    }

    private static long at(String t) {
        return Instant.parse(t).toEpochMilli();
    }

    public static void main(String[] args) {
        ZoneId zone = ZoneId.of("Asia/Jerusalem");
        long now = at("2026-12-23T08:10:00Z");
        check("android.event:start=20261224T090000Z&end=20261224T103000Z&title=a%20%26%20b%3D"
                + "&location=%D7%90&description=x%0Ay",
                CalendarEvents.uri("a & b=", "א", "x\ny", null, at("2026-12-24T09:00:00Z"),
                        at("2026-12-24T10:30:00Z"), false, now, zone, 8192));
        // No times: the next half hour, for an hour.
        check("android.event:start=20261223T083000Z&end=20261223T093000Z",
                CalendarEvents.uri(null, "", null, null, -1, -1, false, now, zone, 8192));
        check("android.event:start=20261224T090000Z&end=20261224T100000Z",
                CalendarEvents.uri(null, null, null, "", at("2026-12-24T09:00:00Z"), 5, false, now,
                        zone, 8192));
        // Repeated: the user's local time.
        check("android.event:start=20261224T110000&end=20261224T120000&rule=FREQ%3DWEEKLY",
                CalendarEvents.uri(null, null, null, "FREQ=WEEKLY", at("2026-12-24T09:00:00Z"),
                        -1, false, now, zone, 8192));
        // All day: days in UTC, the end after the last one.
        check("android.event:start=20261224&end=20261225",
                CalendarEvents.uri(null, null, null, null, at("2026-12-24T00:00:00Z"), -1, true,
                        now, zone, 8192));
        check("android.event:start=20261224&end=20261226",
                CalendarEvents.uri(null, null, null, null, at("2026-12-24T00:00:00Z"),
                        at("2026-12-26T00:00:00Z"), true, now, zone, 8192));
        // A long text is cut between characters; absurd times are times.
        String cut = CalendarEvents.uri("א".repeat(3000), null, null, null, Long.MAX_VALUE,
                Long.MAX_VALUE, false, now, zone, 200);
        check("true", String.valueOf(cut.length() <= 200 && cut.endsWith("%D7%90")
                && cut.contains("start=99980101T000000Z")));
        System.out.println("calendar events: " + sChecks + " checks, " + sFailures + " failures");
        if (sFailures > 0) {
            System.exit(1);
        }
    }
}
