// Andruna: the parts of libandroid.so that stand on system services and
// netd on Android (ADR 0198).
//
// - Networking (android/multinetwork.h): without netd, on the functions of
//   android.net.NetworkUtils (connectivity_jni_no_netd.cpp), so that a
//   network chosen in Java and one chosen here are the same. Raw DNS
//   queries (android_res_*) go to the DNS proxy through libnetd_client.so,
//   as Java's (ADR 0065). Socket tags need netd: ENOSYS, as in Java.
// - AThermal, APerformanceHint and ASystemHealth: a device without a
//   thermal HAL and without a power HAL that takes hints. The status is
//   "none", the headroom unknown (NaN), no hint session can be made, and
//   nothing else is invented.
// - APermissionManager: the activity manager's checkPermission, as AOSP's
//   permission_manager.cpp asks for it through libactivitymanager_aidl.

#define LOG_TAG "libandroid"

#include <android/file_descriptor_jni.h>
#include <android/multinetwork.h>
#include <android/performance_hint.h>
#include <android/permission_manager.h>
#include <android/system_health.h>
#include <android/thermal.h>
#include <android_runtime/AndroidRuntime.h>
#include <binder/IServiceManager.h>
#include <binder/Parcel.h>
#include <errno.h>
#include <jni.h>
#include <netdb.h>
#include <sys/socket.h>

#include <algorithm>
#include <cmath>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

#include "../netd_client.h"

// ---- networking ------------------------------------------------------------

namespace {

// The static methods of NetworkUtils, on a thread attached for the call
// when the runtime does not know it.
class NetworkUtils {
  public:
    NetworkUtils() {
        vm_ = android::AndroidRuntime::getJavaVM();
        if (vm_ == nullptr) {
            return;
        }
        if (vm_->GetEnv(reinterpret_cast<void**>(&env_), JNI_VERSION_1_6) != JNI_OK) {
            env_ = nullptr;
            if (vm_->AttachCurrentThread(&env_, nullptr) != JNI_OK) {
                env_ = nullptr;
                return;
            }
            attached_ = true;
        }
        // The caller's pending exception stays the caller's.
        pending_ = env_->ExceptionOccurred();
        env_->ExceptionClear();
        cls_ = env_->FindClass("android/net/NetworkUtils");
        env_->ExceptionClear();
    }

    ~NetworkUtils() {
        if (env_ == nullptr) {
            return;
        }
        env_->ExceptionClear();
        if (cls_ != nullptr) {
            env_->DeleteLocalRef(cls_);
        }
        if (pending_ != nullptr) {
            env_->Throw(pending_);
            env_->DeleteLocalRef(pending_);
        }
        if (attached_) {
            vm_->DetachCurrentThread();
        }
    }

    // 0, or the error of binding socket `fd` to the network; -1: only whether
    // it could be.
    int bindSocket(jlong handle, int fd = -1) {
        jmethodID m = method("bindSocketToNetworkHandle", "(Ljava/io/FileDescriptor;J)I");
        if (m == nullptr) {
            return ENOSYS;
        }
        jobject javaFd = fd < 0 ? nullptr : AFileDescriptor_create(env_);
        if (fd >= 0) {
            if (javaFd == nullptr || env_->ExceptionCheck()) {
                return ENOMEM;
            }
            AFileDescriptor_setFd(env_, javaFd, fd);
        }
        jint r = env_->CallStaticIntMethod(cls_, m, javaFd, handle);
        int error = env_->ExceptionCheck() ? ENOSYS : -r;
        env_->DeleteLocalRef(javaFd);
        return error;
    }

    // Binding the process: the native says only whether it worked, the
    // same check as for a socket says why not.
    int bindProcess(jlong handle) {
        if (int error = bindSocket(handle); error != 0) {
            return error;
        }
        jmethodID m = method("bindProcessToNetworkHandle", "(J)Z");
        if (m == nullptr) {
            return ENOSYS;
        }
        jboolean ok = env_->CallStaticBooleanMethod(cls_, m, handle);
        return env_->ExceptionCheck() || !ok ? ENONET : 0;
    }

    jlong bound() {
        jmethodID m = method("getBoundNetworkHandleForProcess", "()J");
        if (m == nullptr) {
            return 0;
        }
        jlong r = env_->CallStaticLongMethod(cls_, m);
        return env_->ExceptionCheck() ? 0 : r;
    }

  private:
    jmethodID method(const char* name, const char* signature) {
        if (cls_ == nullptr) {
            return nullptr;
        }
        jmethodID m = env_->GetStaticMethodID(cls_, name, signature);
        env_->ExceptionClear();
        return m;
    }

    JavaVM* vm_ = nullptr;
    JNIEnv* env_ = nullptr;
    jclass cls_ = nullptr;
    jthrowable pending_ = nullptr;
    bool attached_ = false;
};

int result(int error) {
    if (error == 0) {
        return 0;
    }
    errno = error;
    return -1;
}

bool isSocket(int fd) {
    int type = 0;
    socklen_t size = sizeof(type);
    return getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &size) == 0;
}

// The network for host names (android_setprocdns). Host names are resolved
// by the PC, for every network the same.
std::mutex gDnsLock;
net_handle_t gDnsNetwork = NETWORK_UNSPECIFIED;

// The network id for a raw DNS query; 0, else the errno: ENONET also for a
// handle that means no network, as from Android's net.c.
int dnsNetwork(net_handle_t network, unsigned* netId) {
    *netId = static_cast<unsigned>(network >> 32) & 0x7fffffffu;
    if (network == NETWORK_UNSPECIFIED) {
        return 0;
    }
    // Without Network's mark for a query past private DNS.
    int error = NetworkUtils().bindSocket(static_cast<jlong>(network & ~(1ULL << 63)));
    return error == EINVAL ? ENONET : error;
}

}  // namespace

int android_setsocknetwork(net_handle_t network, int fd) {
    if (!isSocket(fd)) {
        return -1;  // errno is getsockopt's: EBADF or ENOTSOCK
    }
    return result(NetworkUtils().bindSocket(static_cast<jlong>(network), fd));
}

int android_setprocnetwork(net_handle_t network) {
    return result(NetworkUtils().bindProcess(static_cast<jlong>(network)));
}

int android_getprocnetwork(net_handle_t* network) {
    if (network == nullptr) {
        return result(EINVAL);
    }
    *network = static_cast<net_handle_t>(NetworkUtils().bound());
    return 0;
}

int android_setprocdns(net_handle_t network) {
    if (int error = NetworkUtils().bindSocket(static_cast<jlong>(network)); error != 0) {
        return result(error);
    }
    std::lock_guard<std::mutex> lock(gDnsLock);
    gDnsNetwork = network;
    return 0;
}

int android_getprocdns(net_handle_t* network) {
    if (network == nullptr) {
        return result(EINVAL);
    }
    {
        std::lock_guard<std::mutex> lock(gDnsLock);
        *network = gDnsNetwork;
    }
    return *network != NETWORK_UNSPECIFIED ? 0 : android_getprocnetwork(network);
}

int android_getaddrinfofornetwork(net_handle_t network, const char* node, const char* service,
                                  const struct addrinfo* hints, struct addrinfo** res) {
    if (int error = NetworkUtils().bindSocket(static_cast<jlong>(network)); error != 0) {
        errno = error;
        return EAI_SYSTEM;
    }
    return getaddrinfo(node, service, hints, res);
}

int android_res_nquery(net_handle_t network, const char* dname, int ns_class, int ns_type,
                       uint32_t flags) {
    unsigned netId = 0;
    int error = dnsNetwork(network, &netId);
    return error != 0 ? -error : resNetworkQuery(netId, dname, ns_class, ns_type, flags);
}

int android_res_nsend(net_handle_t network, const uint8_t* msg, size_t msglen, uint32_t flags) {
    unsigned netId = 0;
    int error = dnsNetwork(network, &netId);
    return error != 0 ? -error : resNetworkSend(netId, msg, msglen, flags);
}

int android_res_nresult(int fd, int* rcode, uint8_t* answer, size_t anslen) {
    return resNetworkResult(fd, rcode, answer, anslen);
}

void android_res_cancel(int nsend_fd) {
    resNetworkCancel(nsend_fd);
}

int android_tag_socket_with_uid(int sockfd, uint32_t, uid_t) {
    return isSocket(sockfd) ? -ENOSYS : -errno;
}

int android_tag_socket(int sockfd, uint32_t tag) {
    return android_tag_socket_with_uid(sockfd, tag, static_cast<uid_t>(-1));
}

int android_untag_socket(int sockfd) {
    return isSocket(sockfd) ? -ENOSYS : -errno;
}

int32_t android_getnetworkblockedreason(int) {
    return ANDROID_NETWORK_BLOCKED_REASON_NONE;
}

// ---- AThermal --------------------------------------------------------------

namespace {

using StatusListener = std::pair<AThermal_StatusCallback, void*>;

struct StatusListeners {
    // Held during a callback, as Android's manager does.
    std::mutex lock;
    std::vector<StatusListener> list;

    std::vector<StatusListener>::iterator find(const StatusListener& l) {
        return std::find(list.begin(), list.end(), l);
    }
};

}  // namespace

struct AThermalManager {
    std::shared_ptr<StatusListeners> listeners = std::make_shared<StatusListeners>();
};

AThermalManager* AThermal_acquireManager() {
    return new AThermalManager();
}

void AThermal_releaseManager(AThermalManager* manager) {
    {
        std::lock_guard<std::mutex> lock(manager->listeners->lock);
        manager->listeners->list.clear();
    }
    delete manager;
}

AThermalStatus AThermal_getCurrentThermalStatus(AThermalManager*) {
    return ATHERMAL_STATUS_NONE;
}

// The status never changes: a listener gets it once, after it registers, as
// from Android's service (on another thread).
int AThermal_registerThermalStatusListener(AThermalManager* manager,
                                           AThermal_StatusCallback callback, void* data) {
    const StatusListener l(callback, data);
    {
        std::lock_guard<std::mutex> lock(manager->listeners->lock);
        if (manager->listeners->find(l) != manager->listeners->list.end()) {
            return EINVAL;
        }
        manager->listeners->list.push_back(l);
    }
    std::thread([listeners = manager->listeners, l] {
        std::lock_guard<std::mutex> lock(listeners->lock);
        if (listeners->find(l) != listeners->list.end()) {
            l.first(l.second, ATHERMAL_STATUS_NONE);
        }
    }).detach();
    return 0;
}

int AThermal_unregisterThermalStatusListener(AThermalManager* manager,
                                             AThermal_StatusCallback callback, void* data) {
    std::lock_guard<std::mutex> lock(manager->listeners->lock);
    auto it = manager->listeners->find(StatusListener(callback, data));
    if (it == manager->listeners->list.end()) {
        return EINVAL;
    }
    manager->listeners->list.erase(it);
    return 0;
}

float AThermal_getThermalHeadroom(AThermalManager*, int) {
    return std::nanf("");
}

int AThermal_getThermalHeadroomThresholds(AThermalManager*, const AThermalHeadroomThreshold**,
                                          size_t*) {
    return ENOSYS;
}

int AThermal_registerThermalHeadroomListener(AThermalManager*, AThermal_HeadroomCallback, void*) {
    return ENOSYS;
}

int AThermal_unregisterThermalHeadroomListener(AThermalManager*, AThermal_HeadroomCallback,
                                               void*) {
    return EINVAL;
}

// ---- APerformanceHint ------------------------------------------------------
//
// The manager is there (an app checks it first), and it makes no session,
// as on a device whose power HAL does not support them.

struct APerformanceHintManager {};

struct AWorkDuration {
    int64_t start = 0;
    int64_t total = 0;
    int64_t cpu = 0;
    int64_t gpu = 0;
};

struct ASessionCreationConfig {};

APerformanceHintManager* APerformanceHint_getManager() {
    static APerformanceHintManager manager;
    return &manager;
}

APerformanceHintSession* APerformanceHint_createSession(APerformanceHintManager*, const int32_t*,
                                                        size_t, int64_t) {
    return nullptr;
}

int APerformanceHint_createSessionUsingConfig(APerformanceHintManager*, ASessionCreationConfig*,
                                              APerformanceHintSession** sessionOut) {
    *sessionOut = nullptr;
    return ENOTSUP;
}

APerformanceHintSession* APerformanceHint_borrowSessionFromJava(JNIEnv*, jobject) {
    return nullptr;
}

int64_t APerformanceHint_getPreferredUpdateRateNanos(APerformanceHintManager*) {
    return -1;
}

int APerformanceHint_getMaxGraphicsPipelineThreadsCount(APerformanceHintManager*) {
    return -1;
}

bool APerformanceHint_isFeatureSupported(APerformanceHintFeature) {
    return false;
}

// There is no session to pass to these.
int APerformanceHint_updateTargetWorkDuration(APerformanceHintSession*, int64_t) {
    return EINVAL;
}
int APerformanceHint_reportActualWorkDuration(APerformanceHintSession*, int64_t) {
    return EINVAL;
}
int APerformanceHint_reportActualWorkDuration2(APerformanceHintSession*, AWorkDuration*) {
    return EINVAL;
}
void APerformanceHint_closeSession(APerformanceHintSession*) {}
int APerformanceHint_setThreads(APerformanceHintSession*, const pid_t*, size_t) {
    return EINVAL;
}
int APerformanceHint_setPreferPowerEfficiency(APerformanceHintSession*, bool) {
    return EINVAL;
}
int APerformanceHint_notifyWorkloadIncrease(APerformanceHintSession*, bool, bool, const char*) {
    return EINVAL;
}
int APerformanceHint_notifyWorkloadReset(APerformanceHintSession*, bool, bool, const char*) {
    return EINVAL;
}
int APerformanceHint_notifyWorkloadSpike(APerformanceHintSession*, bool, bool, const char*) {
    return EINVAL;
}
int APerformanceHint_setNativeSurfaces(APerformanceHintSession*, ANativeWindow**, size_t,
                                       ASurfaceControl**, size_t) {
    return EINVAL;
}

AWorkDuration* AWorkDuration_create() {
    return new AWorkDuration();
}
void AWorkDuration_release(AWorkDuration* d) {
    delete d;
}
void AWorkDuration_setWorkPeriodStartTimestampNanos(AWorkDuration* d, int64_t nanos) {
    d->start = nanos;
}
void AWorkDuration_setActualTotalDurationNanos(AWorkDuration* d, int64_t nanos) {
    d->total = nanos;
}
void AWorkDuration_setActualCpuDurationNanos(AWorkDuration* d, int64_t nanos) {
    d->cpu = nanos;
}
void AWorkDuration_setActualGpuDurationNanos(AWorkDuration* d, int64_t nanos) {
    d->gpu = nanos;
}

// What a configuration holds is for a session, which is never made.
ASessionCreationConfig* ASessionCreationConfig_create() {
    return new ASessionCreationConfig();
}
void ASessionCreationConfig_release(ASessionCreationConfig* config) {
    delete config;
}
void ASessionCreationConfig_setTids(ASessionCreationConfig*, const pid_t*, size_t) {}
void ASessionCreationConfig_setTargetWorkDurationNanos(ASessionCreationConfig*, int64_t) {}
void ASessionCreationConfig_setPreferPowerEfficiency(ASessionCreationConfig*, bool) {}
void ASessionCreationConfig_setGraphicsPipeline(ASessionCreationConfig*, bool) {}
void ASessionCreationConfig_setNativeSurfaces(ASessionCreationConfig*, ANativeWindow**, size_t,
                                              ASurfaceControl**, size_t) {}
void ASessionCreationConfig_setUseAutoTiming(ASessionCreationConfig*, bool, bool) {}

// ---- ASystemHealth ---------------------------------------------------------

struct ACpuHeadroomParams {
    int window = 1000;
    ACpuHeadroomCalculationType type = ACPU_HEADROOM_CALCULATION_TYPE_MIN;
};

struct AGpuHeadroomParams {
    int window = 1000;
    AGpuHeadroomCalculationType type = AGPU_HEADROOM_CALCULATION_TYPE_MIN;
};

ACpuHeadroomParams* ACpuHeadroomParams_create() {
    return new ACpuHeadroomParams();
}
void ACpuHeadroomParams_destroy(ACpuHeadroomParams* p) {
    delete p;
}
void ACpuHeadroomParams_setCalculationWindowMillis(ACpuHeadroomParams* p, int millis) {
    p->window = millis;
}
int ACpuHeadroomParams_getCalculationWindowMillis(ACpuHeadroomParams* p) {
    return p->window;
}
void ACpuHeadroomParams_setCalculationType(ACpuHeadroomParams* p,
                                           ACpuHeadroomCalculationType type) {
    p->type = type;
}
ACpuHeadroomCalculationType ACpuHeadroomParams_getCalculationType(ACpuHeadroomParams* p) {
    return p->type;
}
void ACpuHeadroomParams_setTids(ACpuHeadroomParams*, const int*, size_t) {}

AGpuHeadroomParams* AGpuHeadroomParams_create() {
    return new AGpuHeadroomParams();
}
void AGpuHeadroomParams_destroy(AGpuHeadroomParams* p) {
    delete p;
}
void AGpuHeadroomParams_setCalculationWindowMillis(AGpuHeadroomParams* p, int millis) {
    p->window = millis;
}
int AGpuHeadroomParams_getCalculationWindowMillis(AGpuHeadroomParams* p) {
    return p->window;
}
void AGpuHeadroomParams_setCalculationType(AGpuHeadroomParams* p,
                                           AGpuHeadroomCalculationType type) {
    p->type = type;
}
AGpuHeadroomCalculationType AGpuHeadroomParams_getCalculationType(AGpuHeadroomParams* p) {
    return p->type;
}

int ASystemHealth_getMaxCpuHeadroomTidsSize(size_t*) {
    return ENOTSUP;
}
int ASystemHealth_getCpuHeadroomCalculationWindowRange(int32_t*, int32_t*) {
    return ENOTSUP;
}
int ASystemHealth_getGpuHeadroomCalculationWindowRange(int32_t*, int32_t*) {
    return ENOTSUP;
}
int ASystemHealth_getCpuHeadroom(const ACpuHeadroomParams*, float*) {
    return ENOTSUP;
}
int ASystemHealth_getGpuHeadroom(const AGpuHeadroomParams*, float*) {
    return ENOTSUP;
}
int ASystemHealth_getCpuHeadroomMinIntervalMillis(int64_t*) {
    return ENOTSUP;
}
int ASystemHealth_getGpuHeadroomMinIntervalMillis(int64_t*) {
    return ENOTSUP;
}

// ---- permissions -----------------------------------------------------------

int32_t APermissionManager_checkPermission(const char* permission, pid_t pid, uid_t uid,
                                           int32_t* outResult) {
    // checkPermission in IActivityManager.aidl, whose first methods keep
    // their places for native callers (IActivityManager.h of libbinder).
    constexpr uint32_t kCheckPermission = android::IBinder::FIRST_CALL_TRANSACTION + 8;
    android::sp<android::IBinder> activity =
            android::defaultServiceManager()->checkService(android::String16("activity"));
    if (activity == nullptr) {
        return PERMISSION_MANAGER_STATUS_SERVICE_UNAVAILABLE;
    }
    android::Parcel data;
    android::Parcel reply;
    data.writeInterfaceToken(android::String16("android.app.IActivityManager"));
    data.writeString16(android::String16(permission));
    data.writeInt32(pid);
    data.writeInt32(static_cast<int32_t>(uid));
    android::status_t status = activity->transact(kCheckPermission, data, &reply);
    if (status == android::NO_ERROR) {
        status = reply.readExceptionCode();
    }
    if (status == android::DEAD_OBJECT) {
        return PERMISSION_MANAGER_STATUS_SERVICE_UNAVAILABLE;
    }
    if (status != android::NO_ERROR) {
        return PERMISSION_MANAGER_STATUS_ERROR_UNKNOWN;
    }
    *outResult = reply.readInt32();
    return PERMISSION_MANAGER_STATUS_OK;
}
