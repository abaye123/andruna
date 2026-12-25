package org.andruna.server;

/** {@link DeviceSettings}: the values a device always has. */
public final class DeviceSettingsTest {
    private static void check(DeviceSettings s, String table, String name, String want) {
        String got = s.get(table, name);
        if (want == null ? got != null : !want.equals(got)) {
            throw new AssertionError(table + " " + name + ": " + got + ", not " + want);
        }
    }

    public static void main(String[] args) {
        DeviceSettings.Sources from = new DeviceSettings.Sources();
        from.model = "PC 7";
        DeviceSettings s = new DeviceSettings(from);
        check(s, "secure", "default_input_method", "");
        check(s, "secure", "user_setup_complete", "1");
        check(s, "global", "device_provisioned", "1");
        check(s, "global", "device_name", "PC 7");
        check(s, "global", "airplane_mode_on", "0");

        // They follow the PC.
        check(s, "secure", "location_mode", "0");
        check(s, "global", "wifi_on", "0");
        check(s, "global", "bluetooth_on", "0");
        from.location = () -> true;
        from.wifi = () -> true;
        from.bluetooth = () -> true;
        check(s, "secure", "location_mode", "3");
        check(s, "global", "wifi_on", "1");
        check(s, "global", "bluetooth_on", "1");
        check(s, "global", "auto_time", "0");
        from.autoTime = () -> true;
        check(s, "global", "auto_time", "1");
        check(s, "global", "auto_time_zone", "0");
        from.wifi = () -> null;
        check(s, "global", "wifi_on", null);

        // Each in its own table, and no value for any other.
        check(s, "global", "default_input_method", null);
        check(s, "secure", "airplane_mode_on", null);
        check(s, "secure", "enabled_input_methods", null);
        check(s, "secure", "voice_recognition_service", null);
        check(s, "system", "device_name", null);
        check(s, "config", "device_name", null);
        System.out.println("DeviceSettingsTest: ok");
    }
}
