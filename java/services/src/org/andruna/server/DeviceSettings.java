package org.andruna.server;

import java.util.Map;
import java.util.function.BooleanSupplier;
import java.util.function.Supplier;

/**
 * The {@code Settings.Secure} and {@code Settings.Global} values every
 * Android device has from its first start (ADR 0203, amendment of
 * 2026-12-23), so that apps read them without expecting none. A setting
 * says what the service of its subject says: apps ask either of the two.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class DeviceSettings {
    /** What the settings say about the PC now. */
    static final class Sources {
        /** Whether location is on for the calling app. */
        volatile BooleanSupplier location = () -> false;
        /** Whether Wi-Fi is on; null: Windows does not tell. */
        volatile Supplier<Boolean> wifi = () -> false;
        volatile BooleanSupplier bluetooth = () -> false;
        /** Whether Windows sets its clock and its time zone by itself. */
        volatile BooleanSupplier autoTime = () -> false;
        volatile BooleanSupplier autoTimeZone = () -> false;
        volatile String model = "";
        /** The default speech recogniser's component; null: none is installed. */
        volatile Supplier<String> recognizer = () -> null;
    }

    private static final Supplier<String> NO = () -> "0";
    private static final Supplier<String> YES = () -> "1";

    private final Map<String, Supplier<String>> mSecure;
    private final Map<String, Supplier<String>> mGlobal;

    DeviceSettings(Sources from) {
        mSecure = Map.ofEntries(
                // No accessibility service runs.
                Map.entry("accessibility_enabled", NO),
                Map.entry("touch_exploration_enabled", NO),
                // No input method is chosen: Android writes the empty text.
                Map.entry("default_input_method", () -> ""),
                Map.entry("selected_input_method_subtype", () -> "-1"),
                // Always 1 since Android 8: each installing app is asked about.
                Map.entry("install_non_market_apps", YES),
                // LOCATION_MODE_ON and LOCATION_MODE_OFF.
                Map.entry("location_mode", () -> from.location.getAsBoolean() ? "3" : "0"),
                Map.entry("mock_location", NO),
                Map.entry("user_setup_complete", YES),
                Map.entry("voice_recognition_service", () -> from.recognizer.get()));
        mGlobal = Map.ofEntries(
                Map.entry("adb_enabled", NO),
                Map.entry("airplane_mode_on", NO),
                Map.entry("auto_time", () -> bit(from.autoTime.getAsBoolean())),
                Map.entry("auto_time_zone", () -> bit(from.autoTimeZone.getAsBoolean())),
                Map.entry("bluetooth_on", () -> bit(from.bluetooth.getAsBoolean())),
                Map.entry("data_roaming", NO),
                Map.entry("device_name", () -> from.model),
                Map.entry("device_provisioned", YES),
                // RINGER_MODE_NORMAL
                Map.entry("mode_ringer", () -> "2"),
                Map.entry("stay_on_while_plugged_in", NO),
                Map.entry("transition_animation_scale", () -> "1.0"),
                Map.entry("wifi_on", () -> {
                    Boolean on = from.wifi.get();
                    return on == null ? null : bit(on);
                }),
                Map.entry("window_animation_scale", () -> "1.0"));
    }

    private static String bit(boolean on) {
        return on ? "1" : "0";
    }

    /** The value of {@code name} in {@code table} ({@code secure}, {@code global}), or null. */
    String get(String table, String name) {
        Supplier<String> s = ("secure".equals(table) ? mSecure
                : "global".equals(table) ? mGlobal : Map.<String, Supplier<String>>of()).get(name);
        return s != null ? s.get() : null;
    }
}
