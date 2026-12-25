// Andruna: libframework-connectivity-jni.so, which android.net.NetworkUtils
// (framework-connectivity, compiled into framework.jar) loads in its static
// initializer. On Android these natives go to netd through libnetd_client:
// binding the process or a socket to a network, DNS queries on a given
// network, eBPF socket filters. Andruna has no netd; an app's sockets use
// Windows' network stack and its default route (ADR 0095). So:
//
// - Which networks exist is asked of the system server's connectivity
//   service at each call: they come and go (ADR 0188). A socket bound to one
//   uses its adapter (lx's SO_BINDTOIFINDEX, ADR 0250), found by an address
//   the network's link properties name; the process's binding holds for each
//   socket that is not bound itself. The user's choice of an adapter for the
//   app comes before both.
// - Binding to another network while a VPN is the default one fails with
//   EPERM, as netd answers an app that may not leave its VPN. Binding to a
//   network that does not exist fails with ENONET, as from netd.
// - Host names are resolved by Windows on whatever network it chooses, also
//   for a bound process; binding only the resolution succeeds for a network
//   that exists and changes nothing.
// - DnsResolver's raw queries go to the DNS proxy through libnetd_client.so
//   (netd_client.h), as on Android, and Windows answers them (ADR 0065).
// - eBPF socket filters, TCP repair windows and socket cookies are not
//   available: the calls fail with the errno Linux gives for an unsupported
//   operation, as Java callers expect from these natives.
// - setsockoptBytes is the plain setsockopt.

#include <android/file_descriptor_jni.h>
#include <android/log.h>
#include <errno.h>
#include <jni.h>
#include <nativehelper/JNIHelp.h>
#include <nativehelper/ScopedUtfChars.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/utsname.h>
#include <unistd.h>

#include <atomic>

#include "netd_client.h"

#ifndef SO_BINDTOIFINDEX
#define SO_BINDTOIFINDEX 62
#endif
// lx's own (crates/andruna-lx/src/socket.rs).
#define SO_PROCESS_BINDTOIFINDEX 0x414e4452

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
        properties_ = all_ ? env->GetMethodID(manager, "getLinkProperties",
                                     "(Landroid/net/Network;)Landroid/net/LinkProperties;")
                           : nullptr;
        info_ = properties_ ? env->GetMethodID(manager, "getNetworkInfoForUid",
                                      "(Landroid/net/Network;IZ)Landroid/net/NetworkInfo;")
                            : nullptr;
        netId_ = info_ ? env->GetFieldID(network, "netId", "I") : nullptr;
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

    // The adapter of network `id` in `index`; 0, else the errno.
    int use(jint id, int* index) {
        jobject active = service_ ? env_->CallObjectMethod(service_, active_) : nullptr;
        if (cleared()) {
            active = nullptr;
        }
        jobject network = nullptr;
        if (active != nullptr && env_->GetIntField(active, netId_) == id) {
            network = active;
        } else {
            jobjectArray all = service_ ? static_cast<jobjectArray>(
                                                  env_->CallObjectMethod(service_, all_))
                                        : nullptr;
            if (cleared() || all == nullptr) {
                return ENONET;
            }
            for (jsize i = 0; i < env_->GetArrayLength(all) && network == nullptr; i++) {
                jobject n = env_->GetObjectArrayElement(all, i);
                if (n != nullptr && env_->GetIntField(n, netId_) == id) {
                    network = n;
                } else {
                    env_->DeleteLocalRef(n);
                }
            }
            if (network == nullptr) {
                return ENONET;
            }
            if (active != nullptr && isVpn(active)) {
                return EPERM;
            }
        }
        *index = indexOf(network);
        // Not the network Windows would choose instead.
        return *index > 0 ? 0 : ENONET;
    }

private:
    jclass find(const char* name) {
        jclass c = env_->FindClass(name);
        return cleared() ? nullptr : c;
    }

    // Whether the network's legacy type is TYPE_VPN; also when that cannot
    // be told.
    bool isVpn(jobject network) {
        jobject info = env_->CallObjectMethod(service_, info_, network, 0, JNI_TRUE);
        jclass cls = cleared() || info == nullptr ? nullptr : env_->GetObjectClass(info);
        jmethodID type = cls ? env_->GetMethodID(cls, "getType", "()I") : nullptr;
        if (cleared() || type == nullptr) {
            return true;
        }
        jint t = env_->CallIntMethod(info, type);
        return cleared() || t == 17;
    }

    // The interface index of the adapter that has one of the network's
    // addresses; 0 when there is none.
    int indexOf(jobject network) {
        jobject lp = env_->CallObjectMethod(service_, properties_, network);
        if (cleared() || lp == nullptr) {
            return 0;
        }
        jclass lpClass = env_->GetObjectClass(lp);
        jclass list = find("java/util/List");
        jclass nif = list ? find("java/net/NetworkInterface") : nullptr;
        if (nif == nullptr) {
            return 0;
        }
        jmethodID addresses = env_->GetMethodID(lpClass, "getAddresses", "()Ljava/util/List;");
        jmethodID size = addresses ? env_->GetMethodID(list, "size", "()I") : nullptr;
        jmethodID get = size ? env_->GetMethodID(list, "get", "(I)Ljava/lang/Object;") : nullptr;
        jmethodID by = get ? env_->GetStaticMethodID(nif, "getByInetAddress",
                                     "(Ljava/net/InetAddress;)Ljava/net/NetworkInterface;")
                           : nullptr;
        jmethodID index = by ? env_->GetMethodID(nif, "getIndex", "()I") : nullptr;
        if (cleared() || index == nullptr) {
            return 0;
        }
        jobject all = env_->CallObjectMethod(lp, addresses);
        jint n = cleared() || all == nullptr ? 0 : env_->CallIntMethod(all, size);
        if (cleared()) {
            return 0;
        }
        for (jint i = 0; i < n; i++) {
            jobject a = env_->CallObjectMethod(all, get, i);
            jobject at = cleared() || a == nullptr ? nullptr
                                                   : env_->CallStaticObjectMethod(nif, by, a);
            if (!cleared() && at != nullptr) {
                jint found = env_->CallIntMethod(at, index);
                if (!cleared() && found > 0) {
                    return found;
                }
            }
            env_->DeleteLocalRef(a);
        }
        return 0;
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
    jmethodID properties_ = nullptr;
    jmethodID info_ = nullptr;
    jfieldID netId_ = nullptr;
};

int useNetId(JNIEnv* env, jint id, int* index) {
    *index = 0;
    return id == 0 ? 0 : Networks(env).use(id, index);
}

int useHandle(JNIEnv* env, jlong handle, int* index) {
    *index = 0;
    if (handle == kUnspecified) {
        return 0;
    }
    if ((handle & 0xffffffffL) != kHandleMagic) {
        return EINVAL;
    }
    return useNetId(env, static_cast<jint>(handle >> 32), index);
}

// Points the process's sockets at an adapter; 0, else the errno.
int bindProcess(int index) {
    int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) {
        return errno;
    }
    int r = setsockopt(fd, SOL_SOCKET, SO_PROCESS_BINDTOIFINDEX, &index, sizeof(index));
    int error = r == 0 ? 0 : errno;
    close(fd);
    return error;
}

int fdOf(JNIEnv* env, jobject javaFd) {
    return AFileDescriptor_getFd(env, javaFd);
}

jboolean bindProcessToNetworkHandle(JNIEnv* env, jclass, jlong handle) {
    int index = 0;
    int error = useHandle(env, handle, &index);
    // Nothing to take back when nothing was bound: an app without the
    // INTERNET permission has no socket to say so with.
    if (error == 0 && (index != 0 || gProcessNetwork.load() != kUnspecified)) {
        error = bindProcess(index);
    }
    if (error != 0) {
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
    int index = 0;
    return useNetId(env, netId, &index) == 0 ? JNI_TRUE : JNI_FALSE;
}

jint bindSocketToNetworkHandle(JNIEnv* env, jclass, jobject javaFd, jlong handle) {
    int index = 0;
    if (int error = useHandle(env, handle, &index); error != 0) {
        return -error;
    }
    if (javaFd == nullptr) {
        // libandroid.so asks only whether a socket could be bound.
        return 0;
    }
    int fd = fdOf(env, javaFd);
    return setsockopt(fd, SOL_SOCKET, SO_BINDTOIFINDEX, &index, sizeof(index)) == 0 ? 0 : -errno;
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

// The network id for a raw DNS query; 0, else the errno. The query goes to
// Windows' resolver whatever the network, but only for one that exists. A
// handle that means none is ENONET here, as from Android's libandroid.
int dnsNetwork(JNIEnv* env, jlong handle, unsigned* netId) {
    *netId = 0;
    if (handle == kUnspecified) {
        return 0;
    }
    if ((handle & 0xffffffffL) != kHandleMagic) {
        return ENONET;
    }
    // Without Network's mark for a query past private DNS, which Windows
    // decides about.
    *netId = static_cast<unsigned>(handle >> 32) & 0x7fffffffu;
    int index = 0;
    return useNetId(env, static_cast<jint>(*netId), &index);
}

// The descriptor of a query under way, or the exception for a negative errno.
jobject queryDescriptor(JNIEnv* env, const char* what, int fd) {
    if (fd < 0) {
        jniThrowErrnoException(env, what, -fd);
        return nullptr;
    }
    jobject javaFd = AFileDescriptor_create(env);
    if (javaFd == nullptr) {
        resNetworkCancel(fd);
        return nullptr;
    }
    AFileDescriptor_setFd(env, javaFd, fd);
    return javaFd;
}

jobject networkSend(JNIEnv* env, jclass, jlong handle, jbyteArray message, jint length,
        jint flags) {
    if (message == nullptr) {
        jniThrowNullPointerException(env, "message");
        return nullptr;
    }
    jbyte bytes[ANDRUNA_DNS_COMMAND_MAX];
    unsigned netId = 0;
    int fd = 0;
    if (length < 0 || length > env->GetArrayLength(message)) {
        fd = -EINVAL;
    } else if (length > static_cast<jint>(sizeof(bytes))) {
        fd = -EMSGSIZE;
    } else if (int error = dnsNetwork(env, handle, &netId); error != 0) {
        fd = -error;
    } else {
        env->GetByteArrayRegion(message, 0, length, bytes);
        fd = resNetworkSend(netId, reinterpret_cast<const uint8_t*>(bytes),
                static_cast<size_t>(length), static_cast<uint32_t>(flags));
    }
    return queryDescriptor(env, "resNetworkSend", fd);
}

jobject networkQuery(JNIEnv* env, jclass, jlong handle, jstring name, jint nsClass, jint nsType,
        jint flags) {
    ScopedUtfChars dname(env, name);
    if (dname.c_str() == nullptr) {
        return nullptr;
    }
    unsigned netId = 0;
    int error = dnsNetwork(env, handle, &netId);
    int fd = error != 0 ? -error
                        : resNetworkQuery(netId, dname.c_str(), nsClass, nsType,
                                  static_cast<uint32_t>(flags));
    return queryDescriptor(env, "resNetworkQuery", fd);
}

jobject networkResult(JNIEnv* env, jclass, jobject javaFd) {
    // The size Android's native reads.
    uint8_t answer[8 * 1024];
    int rcode = 0;
    int length = resNetworkResult(fdOf(env, javaFd), &rcode, answer, sizeof(answer));
    AFileDescriptor_setFd(env, javaFd, -1);
    if (length < 0) {
        jniThrowErrnoException(env, "resNetworkResult", -length);
        return nullptr;
    }
    jbyteArray bytes = env->NewByteArray(length);
    if (bytes == nullptr) {
        return nullptr;
    }
    env->SetByteArrayRegion(bytes, 0, length, reinterpret_cast<const jbyte*>(answer));
    jclass cls = env->FindClass("android/net/DnsResolver$DnsResponse");
    jmethodID ctor = cls ? env->GetMethodID(cls, "<init>", "([BI)V") : nullptr;
    return ctor ? env->NewObject(cls, ctor, bytes, rcode) : nullptr;
}

void networkCancel(JNIEnv* env, jclass, jobject javaFd) {
    resNetworkCancel(fdOf(env, javaFd));
    AFileDescriptor_setFd(env, javaFd, -1);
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
        {"resNetworkSend", "(J[BII)Ljava/io/FileDescriptor;", reinterpret_cast<void*>(networkSend)},
        {"resNetworkQuery", "(JLjava/lang/String;III)Ljava/io/FileDescriptor;",
         reinterpret_cast<void*>(networkQuery)},
        {"resNetworkResult", "(Ljava/io/FileDescriptor;)Landroid/net/DnsResolver$DnsResponse;",
         reinterpret_cast<void*>(networkResult)},
        {"resNetworkCancel", "(Ljava/io/FileDescriptor;)V", reinterpret_cast<void*>(networkCancel)},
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
