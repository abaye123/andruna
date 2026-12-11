// Andruna: libmediaparser-jni.so, which android.media.MediaParser
// (framework-media, compiled into framework.jar) loads in its static
// initializer. On Android its one native sends a record of the parsed
// stream to the media.metrics service and ignores the result. Andruna has
// no such service: the record is dropped. The native returns nothing, so no
// caller is told that a record was stored.

#include <jni.h>

extern "C" JNIEXPORT void JNICALL Java_android_media_MediaParser_nativeSubmitMetrics(
        JNIEnv*, jobject, jstring, jstring, jboolean, jstring, jstring, jlong, jlong, jstring,
        jstring, jstring, jint, jint) {
    // No media.metrics: the record is dropped.
}
