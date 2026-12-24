package org.andruna.server;

/**
 * The names of the instances of services and of the processes of isolated
 * ones ({@code android:isolatedProcess}), as Android's ActiveServices makes
 * them. Plain Java, so the host tests run it.
 */
final class ServiceNames {
    private ServiceNames() {}

    /** Throws, as Android, for a name {@code bindIsolatedService} does not take. */
    static void checkInstance(String instance) {
        if (instance == null) {
            return;
        }
        if (instance.isEmpty()) {
            throw new IllegalArgumentException("Illegal instanceName");
        }
        for (int i = 0; i < instance.length(); i++) {
            char c = instance.charAt(i);
            if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')
                    || c == '_' || c == '.')) {
                throw new IllegalArgumentException("Illegal instanceName");
            }
        }
    }

    /** The key of the {@code instance} (null: none is named) of {@code component}. */
    static String record(String component, String instance) {
        return instance == null ? component : component + ":" + instance;
    }

    /**
     * The process of the isolated service {@code className}, whose manifest
     * entry names {@code process} (ActiveServices.getProcessNameForService).
     */
    static String process(String process, String className, String instance) {
        return record(process + ":" + className, instance);
    }

    /** Whether {@code name} is {@code first}, a service's process, or that of an instance. */
    static boolean isProcess(String first, String name) {
        return name.equals(first)
                || (name.startsWith(first + ":") && name.indexOf(':', first.length() + 1) < 0);
    }
}
