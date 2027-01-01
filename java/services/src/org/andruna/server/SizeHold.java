package org.andruna.server;

/**
 * Which activities keep the size they opened with while they are open, and
 * how sysd's {@code activity} reply says it (ADR 0293).
 *
 * <p>An activity that locks its orientation is not rotated on a phone, so
 * many are never created a second time there and cannot be. The window
 * takes such an activity's size when it opens and scales its picture from
 * then on. One that says it takes other sizes follows its window.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class SizeHold {
    /** ActivityInfo.CONFIG_SCREEN_LAYOUT, _SCREEN_SIZE and _SMALLEST_SCREEN_SIZE. */
    static final int SIZE_CHANGES = 0x0100 | 0x0400 | 0x0800;

    /** It keeps no size. */
    static final String NONE = "-";

    private SizeHold() {}

    /**
     * @param resizeable one that is not has a fixed size already (ADR 0031)
     * @param locked it asks for portrait or for landscape
     * @param supportsSizeChanges android.supports_size_changes
     * @param handled the configuration changes it takes itself
     */
    static boolean wanted(boolean resizeable, boolean locked, boolean supportsSizeChanges,
            int handled) {
        return resizeable && locked && !supportsSizeChanges
                && (handled & SIZE_CHANGES) != SIZE_CHANGES;
    }

    /**
     * The reply's word for the opening {@code id}: what the window was told
     * last when that was the same opening, so that asking again changes
     * nothing; else with the size it has ({@code width} 0: none yet).
     *
     * @param last the last word of what the window was told last, or null
     */
    static String word(long id, String last, int width, int height, int density) {
        String own = Long.toString(id);
        if (last != null && (last.equals(own) || last.startsWith(own + ":"))) {
            return last;
        }
        return width > 0 && height > 0 && density > 0
                ? own + ":" + width + "x" + height + "@" + density : own;
    }
}
