// Andruna: android.media.PlaybackParams for the natives of AudioTrack and
// MediaPlayer. An app sets some of its values; the others stay as they are
// (the class throws for a value that was not set, so its fields are read).

#pragma once

#include <jni.h>

namespace andruna {

struct PlaybackRate {
    float speed = 1.0f;
    float pitch = 1.0f;
    jint fallback = 0;  // AUDIO_FALLBACK_MODE_DEFAULT
    jint stretch = 0;   // AUDIO_STRETCH_MODE_DEFAULT
};

// Whether an output plays it: the limits of andruna_audio_set_rate, also for
// a player that has no output yet or none at all. False for NaN.
inline bool isPlayable(const PlaybackRate& r) {
    const float length = r.speed / r.pitch;
    return r.pitch >= 1.0f / 256 && r.pitch <= 256.0f && length >= 0.01f && length <= 20.0f;
}

struct PlaybackParamsClass {
    jclass cls = nullptr;  // global
    jmethodID init = nullptr;
    jfieldID set = nullptr, speed = nullptr, pitch = nullptr;
    jfieldID fallback = nullptr, stretch = nullptr;

    static const PlaybackParamsClass& get(JNIEnv* env) {
        static const PlaybackParamsClass c(env);
        return c;
    }

private:
    explicit PlaybackParamsClass(JNIEnv* env) {
        jclass c = env->FindClass("android/media/PlaybackParams");
        if (!c) return;
        cls = static_cast<jclass>(env->NewGlobalRef(c));
        init = env->GetMethodID(c, "<init>", "()V");
        set = env->GetFieldID(c, "mSet", "I");
        speed = env->GetFieldID(c, "mSpeed", "F");
        pitch = env->GetFieldID(c, "mPitch", "F");
        fallback = env->GetFieldID(c, "mAudioFallbackMode", "I");
        stretch = env->GetFieldID(c, "mAudioStretchMode", "I");
        env->DeleteLocalRef(c);
    }
};

// PlaybackParams.SET_*.
constexpr jint kSetSpeed = 1, kSetPitch = 2, kSetFallback = 4, kSetStretch = 8;

// Takes the values that are set in `params`; false when there are none.
inline bool readPlaybackParams(JNIEnv* env, jobject params, PlaybackRate* r) {
    const PlaybackParamsClass& c = PlaybackParamsClass::get(env);
    const jint set = env->GetIntField(params, c.set);
    if (set & kSetSpeed) r->speed = env->GetFloatField(params, c.speed);
    if (set & kSetPitch) r->pitch = env->GetFloatField(params, c.pitch);
    if (set & kSetFallback) r->fallback = env->GetIntField(params, c.fallback);
    if (set & kSetStretch) r->stretch = env->GetIntField(params, c.stretch);
    return (set & (kSetSpeed | kSetPitch | kSetFallback | kSetStretch)) != 0;
}

inline jobject newPlaybackParams(JNIEnv* env, const PlaybackRate& r) {
    const PlaybackParamsClass& c = PlaybackParamsClass::get(env);
    jobject o = env->NewObject(c.cls, c.init);
    if (!o) return nullptr;
    env->SetIntField(o, c.set, kSetSpeed | kSetPitch | kSetFallback | kSetStretch);
    env->SetFloatField(o, c.speed, r.speed);
    env->SetFloatField(o, c.pitch, r.pitch);
    env->SetIntField(o, c.fallback, r.fallback);
    env->SetIntField(o, c.stretch, r.stretch);
    return o;
}

}  // namespace andruna
