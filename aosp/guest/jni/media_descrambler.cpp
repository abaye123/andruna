// android.media.MediaDescrambler's native for libmedia_jni.so. No CAS
// service exists on a PC, so the constructor always throws
// UnsupportedCasException before native_setup (MediaDescrambler.java); only
// native_init, which the class initializer calls, is ever reached. On
// Android it caches field ids.

#include <jni.h>

extern "C" JNIEXPORT void JNICALL Java_android_media_MediaDescrambler_native_1init(JNIEnv*,
                                                                                   jclass) {}
