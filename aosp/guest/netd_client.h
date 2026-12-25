// Andruna: the raw DNS queries of libnetd_client.so (netd_client_proxy.cpp),
// under the names Android's netd client exports them with. libandroid.so
// (android_res_*) and libframework-connectivity-jni.so (NetworkUtils'
// resNetwork*, for android.net.DnsResolver) call them.

#pragma once

#include <stddef.h>
#include <stdint.h>

// The longest command the DNS proxy reads (crates/andruna-lx/src/inet/dns.rs),
// as netd's: a query message has less than this.
#define ANDRUNA_DNS_COMMAND_MAX 4096

extern "C" {

// Sends the DNS query message `msg` to the proxy. A descriptor that becomes
// readable with the answer, or a negative errno.
int resNetworkSend(unsigned netId, const uint8_t* msg, size_t msglen, uint32_t flags);

// The same with a message made of a name, a class and a type.
int resNetworkQuery(unsigned netId, const char* dname, int ns_class, int ns_type, uint32_t flags);

// Reads the answer of `fd` and closes it: the length of the message in
// `answer` with its response code in `rcode`, or a negative errno.
int resNetworkResult(int fd, int* rcode, uint8_t* answer, size_t anslen);

// Gives up the query of `fd` and closes it.
void resNetworkCancel(int fd);

}  // extern "C"
