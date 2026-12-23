package org.andruna.server;

import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.time.format.DateTimeFormatter;
import java.util.Locale;

/**
 * The event an app asks the calendar to add ({@code ACTION_INSERT} of
 * {@code CalendarContract.Events}), as sysd takes it: one URI,
 * {@code android.event:start=...&end=...&title=...}, which sysd turns into a
 * calendar file for Windows' calendar (ADR 0160).
 *
 * <p>Times as Android's calendar app reads the intent: without a begin the
 * next half hour, without an end an hour later, and an all-day event's as
 * days in UTC. One time is in UTC; a repeated event's is the user's local
 * time, which keeps its hour when the clocks change.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class CalendarEvents {
    static final String SCHEME = "android.event:";

    private static final long HALF_HOUR = 30 * 60_000L;
    private static final long DAY = 24 * 60 * 60_000L;
    /** The years a calendar file can write, with room for time zones. */
    private static final long MIN = Instant.parse("0002-01-01T00:00:00Z").toEpochMilli();
    private static final long MAX = Instant.parse("9998-01-01T00:00:00Z").toEpochMilli();

    private CalendarEvents() {}

    /** @param begin, end milliseconds since 1970, or a negative number for none */
    static String uri(String title, String location, String description, String rule, long begin,
            long end, boolean allDay, long now, ZoneId zone, int limit) {
        boolean repeats = rule != null && !rule.isEmpty();
        if (begin < 0) {
            begin = (now / HALF_HOUR + 1) * HALF_HOUR;
            end = -1;
        }
        String from;
        String to;
        if (allDay) {
            long first = Math.floorDiv(clamp(begin), DAY) * DAY;
            // The end is the day after the last one.
            long last = Math.max(Math.floorDiv(clamp(end) + DAY - 1, DAY) * DAY, first + DAY);
            from = time("yyyyMMdd", first, ZoneOffset.UTC);
            to = time("yyyyMMdd", last, ZoneOffset.UTC);
        } else {
            begin = clamp(begin);
            end = end < begin ? begin + 2 * HALF_HOUR : clamp(end);
            String pattern = repeats ? "yyyyMMdd'T'HHmmss" : "yyyyMMdd'T'HHmmss'Z'";
            ZoneId in = repeats ? zone : ZoneOffset.UTC;
            from = time(pattern, begin, in);
            to = time(pattern, end, in);
        }
        StringBuilder b = new StringBuilder(SCHEME).append("start=").append(from)
                .append("&end=").append(to);
        if (repeats) {
            add(b, "rule", rule, limit);
        }
        add(b, "title", title, limit);
        add(b, "location", location, limit);
        add(b, "description", description, limit);
        return b.toString();
    }

    private static long clamp(long t) {
        return Math.min(Math.max(t, MIN), MAX);
    }

    private static String time(String pattern, long millis, ZoneId zone) {
        return DateTimeFormatter.ofPattern(pattern, Locale.ROOT)
                .format(Instant.ofEpochMilli(millis).atZone(zone));
    }

    /** Adds a field, a long one cut where the URI reaches {@code limit}. */
    private static void add(StringBuilder b, String key, String value, int limit) {
        if (value == null || value.isEmpty()) {
            return;
        }
        b.append('&').append(key).append('=');
        for (int i = 0; i < value.length(); ) {
            int c = value.codePointAt(i);
            i += Character.charCount(c);
            String e = URLEncoder.encode(new String(Character.toChars(c)), StandardCharsets.UTF_8)
                    .replace("+", "%20");
            if (b.length() + e.length() > limit) {
                return;
            }
            b.append(e);
        }
    }
}
