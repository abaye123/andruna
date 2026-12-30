// LINK: -lnsdep -lnspub
// An application's library in namespace_test's first library directory.
// It loads libnspub.so of the default namespace, after libnsdep.so of its
// own namespace, which exports ns_dep_value too.

int ns_dep_value(void);
int nspub_value(void);

int ns_user_dep(void) { return ns_dep_value(); }

int ns_user_pub(void) { return nspub_value(); }
