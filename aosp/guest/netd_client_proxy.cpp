// Andruna: libnetd_client.so, which bionic's libc loads when it starts
// (bionic/libc/bionic/NetdClient.cpp, netdClientInitImpl) to reach netd.
// Andruna has no netd: an app's sockets use Windows' network stack (ADR
// 0100), and lx answers netd's DNS proxy protocol at /dev/socket/dnsproxyd
// from Windows' resolver (crates/andruna-lx/src/inet/dns.rs).
//
// bionic's getaddrinfo, gethostbyname and gethostbyaddr ask that proxy only
// through the dispatch entry this library fills in (dnsOpenProxy). Without
// the library the entry returns -1, and bionic falls back to its own
// resolver, which has no name servers (netd gives them on Android): every
// name lookup of an app (java.net.InetAddress, OkHttp, the platform's
// HttpURLConnection) times out and fails with EAI_NODATA.
//
// So this library provides what reaches the proxy, as netd's client does:
// - dnsOpenProxy: a stream connection to /dev/socket/dnsproxyd, or -1 (and
//   bionic's own resolver) when ANDROID_DNS_MODE is "local", as on Android;
// - netIdForResolv: the network id as given (one network, ADR 0095);
// - resNetworkSend, resNetworkQuery, resNetworkResult, resNetworkCancel
//   (netd_client.h): the raw DNS queries of android.net.DnsResolver and the
//   NDK, the proxy's command "resnsend" (ADR 0065).
// The socket calls (accept4, connect, socket, send*) keep libc's own: there
// is no netd to mark sockets for.

#include "netd_client.h"

#include <arpa/nameser.h>
#include <endian.h>
#include <errno.h>
#include <resolv.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace {

int dnsOpenProxy() {
    const char* mode = getenv("ANDROID_DNS_MODE");
    if (mode != nullptr && strcmp(mode, "local") == 0) {
        errno = ENOSYS;
        return -1;
    }
    int s = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (s < 0) {
        return -1;
    }
    sockaddr_un addr = {};
    addr.sun_family = AF_UNIX;
    static const char kPath[] = "/dev/socket/dnsproxyd";
    memcpy(addr.sun_path, kPath, sizeof(kPath));
    if (connect(s, reinterpret_cast<const sockaddr*>(&addr), sizeof(addr)) != 0) {
        int e = errno;
        close(s);
        errno = e;
        return -1;
    }
    return s;
}

unsigned netIdForResolv(unsigned netId) {
    return netId;
}

// All of `data`; 0 or the errno.
int sendAll(int fd, const char* data, size_t size) {
    while (size > 0) {
        ssize_t n = TEMP_FAILURE_RETRY(send(fd, data, size, MSG_NOSIGNAL));
        if (n < 0) {
            return errno;
        }
        data += n;
        size -= static_cast<size_t>(n);
    }
    return 0;
}

// Exactly `size` bytes; 0 or the errno, EREMOTEIO when the answer ends
// before.
int readAll(int fd, void* data, size_t size) {
    char* to = static_cast<char*>(data);
    while (size > 0) {
        ssize_t n = TEMP_FAILURE_RETRY(read(fd, to, size));
        if (n < 0) {
            return errno;
        }
        if (n == 0) {
            return EREMOTEIO;
        }
        to += n;
        size -= static_cast<size_t>(n);
    }
    return 0;
}

int readInt(int fd, int32_t* value) {
    uint32_t v = 0;
    int error = readAll(fd, &v, sizeof(v));
    *value = static_cast<int32_t>(be32toh(v));
    return error;
}

// Reads what resNetworkResult gives; `fd` stays open.
int readResult(int fd, int* rcode, uint8_t* answer, size_t anslen) {
    int32_t code = 0;
    if (int error = readInt(fd, &code); error != 0) {
        return -error;
    }
    if (code < 0) {
        return code;
    }
    int32_t size = 0;
    if (readInt(fd, &size) != 0 || size < 0) {
        return -EREMOTEIO;
    }
    *rcode = code;
    if (static_cast<size_t>(size) > anslen) {
        return -EMSGSIZE;
    }
    return readAll(fd, answer, static_cast<size_t>(size)) == 0 ? size : -EREMOTEIO;
}

}  // namespace

extern "C" __attribute__((visibility("default"))) void netdClientInitDnsOpenProxy(
        int (**function)()) {
    if (function != nullptr) {
        *function = dnsOpenProxy;
    }
}

extern "C" __attribute__((visibility("default"))) void netdClientInitNetIdForResolv(
        unsigned (**function)(unsigned)) {
    if (function != nullptr) {
        *function = netIdForResolv;
    }
}

#define NETD_CLIENT_EXPORT extern "C" __attribute__((visibility("default")))

NETD_CLIENT_EXPORT int resNetworkSend(
        unsigned netId, const uint8_t* msg, size_t msglen, uint32_t flags) {
    char command[ANDRUNA_DNS_COMMAND_MAX];
    int head = snprintf(command, sizeof(command), "resnsend %u %u ", netId, flags);
    // Fails when the message, its padding and a NUL have no room.
    int text = b64_ntop(msg, msglen, command + head, sizeof(command) - static_cast<size_t>(head));
    if (text < 0) {
        return -EMSGSIZE;
    }
    int fd = dnsOpenProxy();
    if (fd < 0) {
        return -errno;
    }
    if (int error = sendAll(fd, command, static_cast<size_t>(head + text) + 1); error != 0) {
        close(fd);
        return -error;
    }
    return fd;
}

NETD_CLIENT_EXPORT int resNetworkQuery(
        unsigned netId, const char* dname, int ns_class, int ns_type, uint32_t flags) {
    uint8_t msg[NS_PACKETSZ];
    int len = res_mkquery(
            ns_o_query, dname, ns_class, ns_type, nullptr, 0, nullptr, msg, sizeof(msg));
    // Not a name that a message can hold.
    return len < 0 ? -EINVAL : resNetworkSend(netId, msg, static_cast<size_t>(len), flags);
}

NETD_CLIENT_EXPORT int resNetworkResult(int fd, int* rcode, uint8_t* answer, size_t anslen) {
    if (fd < 0) {
        return -EBADF;
    }
    int result = readResult(fd, rcode, answer, anslen);
    close(fd);
    return result;
}

NETD_CLIENT_EXPORT void resNetworkCancel(int fd) {
    if (fd >= 0) {
        close(fd);
    }
}
