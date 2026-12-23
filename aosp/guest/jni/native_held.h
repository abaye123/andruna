// Andruna: the native half of a Java object that one thread may release
// while another one is inside a native method of it, as media apps do. The
// object's long field holds a std::shared_ptr<T>*, so that whoever took the
// half out of the field keeps it until its method returns. What release
// closed stays closed: a method that comes too late finds the host's
// handles gone, or a `released` mark where it would open something.

#pragma once

#include <jni.h>

#include <memory>
#include <mutex>
#include <utility>

namespace andruna {

// Guards the fields themselves, never held for longer than a copy.
inline std::mutex& heldLock() {
    static std::mutex m;
    return m;
}

// A use of the native half; empty once it was released.
template <typename T>
class Held {
public:
    Held() = default;
    explicit Held(std::shared_ptr<T> p) : mP(std::move(p)) {}
    T* get() const { return mP.get(); }
    T* operator->() const { return mP.get(); }
    operator T*() const { return mP.get(); }

private:
    std::shared_ptr<T> mP;
};

template <typename T>
Held<T> heldOf(JNIEnv* env, jobject o, jfieldID field) {
    std::lock_guard<std::mutex> g(heldLock());
    auto* p = reinterpret_cast<std::shared_ptr<T>*>(env->GetLongField(o, field));
    return p != nullptr ? Held<T>(*p) : Held<T>();
}

template <typename T>
void setHeld(JNIEnv* env, jobject o, jfieldID field, std::shared_ptr<T> p) {
    std::lock_guard<std::mutex> g(heldLock());
    env->SetLongField(o, field, reinterpret_cast<jlong>(new std::shared_ptr<T>(std::move(p))));
}

// Empties the field; only one caller gets what was in it.
template <typename T>
Held<T> takeHeld(JNIEnv* env, jobject o, jfieldID field) {
    std::unique_ptr<std::shared_ptr<T>> p;
    std::lock_guard<std::mutex> g(heldLock());
    p.reset(reinterpret_cast<std::shared_ptr<T>*>(env->GetLongField(o, field)));
    env->SetLongField(o, field, 0);
    return p != nullptr ? Held<T>(std::move(*p)) : Held<T>();
}

}  // namespace andruna
