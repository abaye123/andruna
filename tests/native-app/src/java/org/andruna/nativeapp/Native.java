package org.andruna.nativeapp;

/** The natives of libnativetest.so (jni/nativetest.c). */
final class Native {
    private Native() {}

    /** How often JNI_OnLoad ran. Registered by JNI_OnLoad (RegisterNatives). */
    static native int onLoadCount();

    /** a + b. Registered by JNI_OnLoad. */
    static native int add(int a, int b);

    /** dlopen from the library: "ok" or "refused: <dlerror>". Registered. */
    static native String probe(String name);

    /** The path of libnativetest.so (dladdr). Registered. */
    static native String where();

    /** libnativedep.so's value: found by name (Java_..._depValue). */
    static native int depValue();

    /**
     * Installs a SIGSEGV handler that ends the process with 191, as a crash
     * reporter does: sigaction's result. Registered.
     */
    static native int installSegvHandler();

    /**
     * The checks of libnativendk.so (jni/nativendk.c) with the clip at
     * `offset` of `fd`: one line each. Found by name.
     */
    static native String ndk(int fd, long offset, long length);
}
