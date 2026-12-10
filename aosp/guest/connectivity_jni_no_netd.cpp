// Andruna: libframework-connectivity-jni.so, which android.net.NetworkUtils
// (framework-connectivity, compiled into framework.jar) loads in its static
// initializer. On Android these natives go to netd through libnetd_client:
// binding the process or a socket to a network, DNS queries on a given
// network, eBPF socket filters. Andruna has no netd; an app's sockets use
// Windows' network stack and its default route (ADR 0095). So:
//
// - Which networks exist is asked of the system server's connectivity
//   service at each call: they come and go (ADR 0188). Binding the process,
//   its DNS or a socket to the default network, which Windows routes the
//   sockets through, or to "unspecified" succeeds and changes nothing.
//   Binding to another network of the service (the one that carries a VPN,
//   or the one a handover leaves) fails with EPERM, as netd answers an app
//   that may not leave its VPN: Windows would not use it. Binding to a
//   network that does not exist fails with ENONET, as from netd. A binding
//   does not outlive its network on Android either, but there the socket
//   calls fail; here they use Windows' route.
// - DNS queries on a chosen network (DnsResolver's raw queries), eBPF
//   socket filters, TCP repair windows and socket cookies are not available:
//   the calls fail with the errno Linux gives for an unsupported operation,
//   as Java callers expect from these natives.
// - setsockoptBytes is the plain setsockopt.

#include <android/file_descriptor_jni.h>
#include <android/log.h>
#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/utsname.h>

#include <atomic>

namespace {

// android.net.Network.getNetworkHandle(): (netId << 32) | HANDLE_MAGIC.
constexpr jlong kHandleMagic = 0xcafed00dL;
constexpr jlong kUnspecified = 0;

std::atomic<jlong> gProcessNetwork{kUnspecified};

// The connectivity service's answers; every failure (no service in this
// process, a dead system server) is "no network", never an exception.
class Networks {
public:
    explicit Networks(JNIEnv* env) : env_(env) {
        if (env->PushLocalFrame(32) != 0) {
            env->ExceptionClear();
            return;
        }
        framed_ = true;
        jclass sm = find("android/os/ServiceManager");
        jclass stub = sm ? find("android/net/IConnectivityManager$Stub") : nullptr;
        jclass manager = stub ? find("android/net/IConnectivityManager") : nullptr;
        jclass network = manager ? find("android/net/Network") : nullptr;
        if (network == nullptr) {
            return;
        }
        jmethodID get = env->GetStaticMethodID(
                sm, "getService", "(Ljava/lang/String;)Landroid/os/IBinder;");
        jmethodID as = get ? env->GetStaticMethodID(stub, "asInterface",
                                     "(Landroid/os/IBinder;)Landroid/net/IConnectivityManager;")
                           : nullptr;
        active_ = as ? env->GetMethodID(manager, "getActiveNetwork", "()Landroid/net/Network;")
                     : nullptr;
        all_ = active_ ? env->GetMethodID(manager, "getAllNetworks", "()[Landroid/net/Network;")
                       : nullptr;
        netId_ = all_ ? env->GetFieldID(network, "netId", "I") : nullptr;
        jstring name = netId_ ? env->NewStringUTF("connectivity") : nullptr;
        jobject binder = name ? env->CallStaticObjectMethod(sm, get, name) : nullptr;
        if (!cleared() && binder != nullptr) {
            jobject service = env->CallStaticObjectMethod(stub, as, binder);
            service_ = cleared() ? nullptr : service;
        }
    }

    ~Networks() {
        if (framed_) {
            env_->PopLocalFrame(nullptr);
        }
    }

    Networks(const Networks&) = delete;
    Networks& operator=(const Networks&) = delete;

    // The default network's id, 0 without one.
    jint active() {
        if (service_ == nullptr) {
            return 0;
        }
        jobject n = env_->CallObjectMethod(service_, active_);
        return cleared() || n == nullptr ? 0 : env_->GetIntField(n, netId_);
    }

    // 0 when sockets use network `id`, else the errno.
    int use(jint id) {
        if (id == active() && id != 0) {
            return 0;
        }
        jobjectArray all = service_ ? static_cast<jobjectArray>(
                                              env_->CallObjectMethod(service_, all_))
                                    : nullptr;
        if (cleared() || all == nullptr) {
            return ENONET;
        }
        for (jsize i = 0; i < env_->GetArrayLength(all); i++) {
            jobject n = env_->GetObjectArrayElement(all, i);
            if (n != nullptr && env_->GetIntField(n, netId_) == id) {
                return EPERM;
            }
            env_->DeleteLocalRef(n);
        }
        return ENONET;
    }

private:
    jclass find(const char* name) {
        jclass c = env_->FindClass(name);
        return cleared() ? nullptr : c;
    }

    // Whether the last call threw; the exception is cleared.
    bool cleared() {
        if (!env_->ExceptionCheck()) {
            return false;
        }
        env_->ExceptionClear();
        return true;
    }

    JNIEnv* env_;
    bool framed_ = false;
    jobject service_ = nullptr;
    jmethodID active_ = nullptr;
    jmethodID all_ = nullptr;
    jfieldID netId_ = nullptr;
};

int useNetId(JNIEnv* env, jint id) {
    return id == 0 ? 0 : Networks(env).use(id);
}

int useHandle(JNIEnv* env, jlong handle) {
    if (handle == kUnspecified) {
        return 0;
    }
    if ((handle & 0xffffffffL) != kHandleMagic) {
        return EINVAL;
    }
    return useNetId(env, static_cast<jint>(handle >> 32));
}

int fdOf(JNIEnv* env, jobject javaFd) {
    return AFileDescriptor_getFd(env, javaFd);
}

jboolean bindProcessToNetworkHandle(JNIEnv* env, jclass, jlong handle) {
    if (int error = useHandle(env, handle); error != 0) {
        errno = error;
        return JNI_FALSE;
    }
    gProcessNetwork.store(handle);
    return JNI_TRUE;
}

jlong getBoundNetworkHandleForProcess(JNIEnv*, jclass) {
    return gProcessNetwork.load();
}

jboolean bindProcessToNetworkForHostResolution(JNIEnv* env, jclass, jint netId) {
    return useNetId(env, netId) == 0 ? JNI_TRUE : JNI_FALSE;
}

jint bindSocketToNetworkHandle(JNIEnv* env, jclass, jobject, jlong handle) {
    return -useHandle(env, handle);
}

void attachDropAllBPFFilter(JNIEnv* env, jclass, jobject) {
    jniThrowExceptionFmt(env, "java/net/SocketException",
            "setsockopt(SO_ATTACH_FILTER): %s", strerror(ENOPROTOOPT));
}

void detachBPFFilter(JNIEnv* env, jclass, jobject) {
    jniThrowExceptionFmt(env, "java/net/SocketException",
            "setsockopt(SO_DETACH_FILTER): %s", strerror(ENOPROTOOPT));
}

jobject getTcpRepairWindow(JNIEnv* env, jclass, jobject) {
    jniThrowErrnoException(env, "getsockopt : TCP_REPAIR_WINDOW", ENOPROTOOPT);
    return nullptr;
}

jobject resNetworkSend(JNIEnv* env, jclass, jlong, jbyteArray, jint, jint) {
    jniThrowErrnoException(env, "resNetworkSend", ENOSYS);
    return nullptr;
}

jobject resNetworkQuery(JNIEnv* env, jclass, jlong, jstring, jint, jint, jint) {
    jniThrowErrnoException(env, "resNetworkQuery", ENOSYS);
    return nullptr;
}

jobject resNetworkResult(JNIEnv* env, jclass, jobject) {
    jniThrowErrnoException(env, "resNetworkResult", ENOSYS);
    return nullptr;
}

void resNetworkCancel(JNIEnv*, jclass, jobject) {
    // Nothing was started.
}

jobject getDnsNetwork(JNIEnv* env, jclass) {
    // Host names are resolved on the default network, when there is one.
    jint id = Networks(env).active();
    if (id == 0) {
        jniThrowErrnoException(env, "getDnsNetwork", ENONET);
        return nullptr;
    }
    jclass cls = env->FindClass("android/net/Network");
    if (cls == nullptr) {
        return nullptr;
    }
    jmethodID ctor = env->GetMethodID(cls, "<init>", "(I)V");
    if (ctor == nullptr) {
        return nullptr;
    }
    return env->NewObject(cls, ctor, id);
}

void setsockoptBytes(JNIEnv* env, jclass, jobject javaFd, jint level, jint option,
        jbyteArray javaBytes) {
    int fd = fdOf(env, javaFd);
    jsize len = env->GetArrayLength(javaBytes);
    jbyte* bytes = env->GetByteArrayElements(javaBytes, nullptr);
    int rv = setsockopt(fd, level, option, bytes, static_cast<socklen_t>(len));
    int err = errno;
    env->ReleaseByteArrayElements(javaBytes, bytes, JNI_ABORT);
    if (rv != 0) {
        jniThrowErrnoException(env, "setsockoptBytes", err);
    }
}

jboolean isKernel64Bit(JNIEnv*, jclass) {
    utsname u;
    if (uname(&u) != 0) {
        return sizeof(void*) == 8 ? JNI_TRUE : JNI_FALSE;
    }
    return strstr(u.machine, "64") != nullptr ? JNI_TRUE : JNI_FALSE;
}

jboolean isKernelX86(JNIEnv*, jclass) {
    utsname u;
    if (uname(&u) != 0) {
        return JNI_FALSE;
    }
    return strncmp(u.machine, "x86", 3) == 0 || strncmp(u.machine, "i686", 4) == 0
            ? JNI_TRUE
            : JNI_FALSE;
}

jlong getSocketCookie(JNIEnv* env, jclass, jobject) {
    jniThrowErrnoException(env, "getsockopt(SO_COOKIE)", ENOPROTOOPT);
    return 0;
}

const JNINativeMethod kMethods[] = {
        {"bindProcessToNetworkHandle", "(J)Z", reinterpret_cast<void*>(bindProcessToNetworkHandle)},
        {"getBoundNetworkHandleForProcess", "()J",
         reinterpret_cast<void*>(getBoundNetworkHandleForProcess)},
        {"bindProcessToNetworkForHostResolution", "(I)Z",
         reinterpret_cast<void*>(bindProcessToNetworkForHostResolution)},
        {"bindSocketToNetworkHandle", "(Ljava/io/FileDescriptor;J)I",
         reinterpret_cast<void*>(bindSocketToNetworkHandle)},
        {"attachDropAllBPFFilter", "(Ljava/io/FileDescriptor;)V",
         reinterpret_cast<void*>(attachDropAllBPFFilter)},
        {"detachBPFFilter", "(Ljava/io/FileDescriptor;)V", reinterpret_cast<void*>(detachBPFFilter)},
        {"getTcpRepairWindow",
         "(Ljava/io/FileDescriptor;)Landroid/net/connectivity/android/net/TcpRepairWindow;",
         reinterpret_cast<void*>(getTcpRepairWindow)},
        {"resNetworkSend", "(J[BII)Ljava/io/FileDescriptor;", reinterpret_cast<void*>(resNetworkSend)},
        {"resNetworkQuery", "(JLjava/lang/String;III)Ljava/io/FileDescriptor;",
         reinterpret_cast<void*>(resNetworkQuery)},
        {"resNetworkResult", "(Ljava/io/FileDescriptor;)Landroid/net/DnsResolver$DnsResponse;",
         reinterpret_cast<void*>(resNetworkResult)},
        {"resNetworkCancel", "(Ljava/io/FileDescriptor;)V", reinterpret_cast<void*>(resNetworkCancel)},
        {"getDnsNetwork", "()Landroid/net/Network;", reinterpret_cast<void*>(getDnsNetwork)},
        {"setsockoptBytes", "(Ljava/io/FileDescriptor;II[B)V",
         reinterpret_cast<void*>(setsockoptBytes)},
        {"isKernel64Bit", "()Z", reinterpret_cast<void*>(isKernel64Bit)},
        {"isKernelX86", "()Z", reinterpret_cast<void*>(isKernelX86)},
        {"getSocketCookie", "(Ljava/io/FileDescriptor;)J", reinterpret_cast<void*>(getSocketCookie)},
};

}  // namespace

extern "C" jint JNI_OnLoad(JavaVM* vm, void*) {
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) != JNI_OK) {
        return JNI_ERR;
    }
    jclass cls = env->FindClass("android/net/NetworkUtils");
    if (cls == nullptr) {
        __android_log_print(ANDROID_LOG_ERROR, "connectivity_jni",
                "android/net/NetworkUtils not found");
        return JNI_ERR;
    }
    // Register each method on its own: a method the build left out of
    // NetworkUtils is skipped instead of failing the whole library. It is
    // looked up first: a failed registration dumps the class to the log.
    for (const JNINativeMethod& m : kMethods) {
        if (env->GetStaticMethodID(cls, m.name, m.signature) == nullptr
                || env->RegisterNatives(cls, &m, 1) < 0) {
            env->ExceptionClear();
            __android_log_print(ANDROID_LOG_WARN, "connectivity_jni",
                    "NetworkUtils.%s%s is not in this build", m.name, m.signature);
        }
    }
    env->DeleteLocalRef(cls);
    return JNI_VERSION_1_6;
}
