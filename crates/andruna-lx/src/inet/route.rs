//! Which of the PC's adapters a connection uses (ADR 0250).
//!
//! Windows chooses one by its routes. The user's choice for the app comes
//! before the app's own for a socket (`SO_BINDTOIFINDEX`, what
//! `Network.bindSocket` sets here) and for the process
//! ([`set_process`], `bindProcessToNetwork`). It is carried out with
//! `IP_UNICAST_IF` and `IPV6_UNICAST_IF` before each connection and each
//! datagram; a connection that is there stays where it is. The PC itself is
//! reached through no adapter.
//!
//! This is no boundary against the app: code that calls Windows itself does
//! not come through here.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use super::local;
use crate::errno::{Errno, SysResult};
use crate::linux::errno as le;
use crate::linux::net::{IPPROTO_IP, IPPROTO_IPV6};
use crate::sys::net::Sock;
use crate::util::lock;

/// `IP_UNICAST_IF` and `IPV6_UNICAST_IF` are the same number.
const UNICAST_IF: i32 = 31;
/// `IP_MULTICAST_IF` and `IPV6_MULTICAST_IF` too.
const MULTICAST_IF: i32 = 9;

/// The user's choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The adapter Windows chooses.
    Auto,
    /// The one with this interface index.
    Adapter(u32),
    /// One that is not connected, and the user wants no other.
    Gone,
}

static USER: Mutex<Route> = Mutex::new(Route::Auto);
static PROCESS: AtomicU32 = AtomicU32::new(0);

/// Sets the user's choice for the app.
pub fn set_user(r: Route) {
    *lock(&USER) = r;
}

/// Sets the app's own choice for its process; 0 takes it back.
pub fn set_process(index: u32) {
    PROCESS.store(index, Ordering::Relaxed);
}

/// The app's own choice for its process, 0 for none.
pub fn process() -> u32 {
    PROCESS.load(Ordering::Relaxed)
}

/// The adapter for a socket the app bound to `own` (0: to none); 0: the one
/// Windows chooses.
fn choose(user: Route, own: u32, process: u32) -> SysResult<u32> {
    match user {
        Route::Gone => Err(Errno(le::ENETUNREACH)),
        Route::Adapter(i) => Ok(i),
        Route::Auto if own != 0 => Ok(own),
        Route::Auto => Ok(process),
    }
}

/// The value of the options: IPv4 takes the index in network byte order.
fn value(v4: bool, index: u32) -> [u8; 4] {
    if v4 {
        index.to_be_bytes()
    } else {
        index.to_ne_bytes()
    }
}

/// Points `sock` at the adapter for `target`. `set` is what it points at
/// now. An adapter that is gone is an error, never another adapter.
pub(super) fn apply(sock: &Sock, own: u32, set: &mut u32, target: &SocketAddr) -> SysResult<()> {
    let user = *lock(&USER);
    if user == Route::Auto && own == 0 && process() == 0 && *set == 0 {
        return Ok(());
    }
    let ip = target.ip().to_canonical();
    if local::is_own_lately(ip) {
        // An adapter would not lead there.
        return point(sock, 0, set, ip.is_ipv4());
    }
    let index = choose(user, own, process())?;
    if ip.is_multicast() && matches!(user, Route::Adapter(_)) {
        let (level, v4) = level(ip.is_ipv4());
        sock.setsockopt(level, MULTICAST_IF, &value(v4, index))
            .map_err(|_| Errno(le::ENETUNREACH))?;
    }
    point(sock, index, set, ip.is_ipv4())
}

fn level(v4: bool) -> (i32, bool) {
    (if v4 { IPPROTO_IP } else { IPPROTO_IPV6 }, v4)
}

fn point(sock: &Sock, index: u32, set: &mut u32, v4: bool) -> SysResult<()> {
    if index == 0 && *set == 0 {
        return Ok(());
    }
    let (level, v4) = level(v4);
    sock.setsockopt(level, UNICAST_IF, &value(v4, index))
        .map_err(|_| Errno(le::ENETUNREACH))?;
    *set = index;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_comes_first_then_the_socket_then_the_process() {
        assert_eq!(choose(Route::Auto, 0, 0), Ok(0));
        assert_eq!(choose(Route::Auto, 0, 7), Ok(7));
        assert_eq!(choose(Route::Auto, 5, 7), Ok(5));
        assert_eq!(choose(Route::Adapter(3), 5, 7), Ok(3));
        assert_eq!(choose(Route::Gone, 5, 7), Err(Errno(le::ENETUNREACH)));
        assert_eq!(value(true, 5), [0, 0, 0, 5]);
        assert_eq!(value(false, 5), 5u32.to_ne_bytes());
    }

    #[test]
    fn windows_takes_the_adapter_for_either_family_and_the_pc_needs_none() {
        let _turn = lock(&crate::inet::tests::PROCESS_WIDE);
        // An adapter that is there: Windows checks the index.
        let index = crate::sys::netif::adapters()
            .unwrap()
            .iter()
            .find(|a| a.up)
            .map(|a| a.index)
            .unwrap();
        for (family, target) in [
            (2, "192.0.2.1:9"),
            (23, "[2001:db8::1]:9"),
            (23, "[::ffff:192.0.2.1]:9"),
        ] {
            crate::sys::net::startup();
            let s = Sock::new(family, 2, 17).unwrap();
            if family == 23 {
                s.setsockopt(IPPROTO_IPV6, 27, &0i32.to_ne_bytes()).unwrap();
            }
            let to: SocketAddr = target.parse().unwrap();
            let v4 = to.ip().to_canonical().is_ipv4();
            let now = || {
                let mut b = [0u8; 4];
                s.getsockopt(level(v4).0, UNICAST_IF, &mut b).unwrap();
                // Read back in the PC's byte order for either family.
                u32::from_ne_bytes(b)
            };
            let mut set = 0;
            apply(&s, index, &mut set, &to).unwrap();
            assert_eq!((set, now()), (index, index), "{target}");
            // The PC itself, on the same socket.
            let own: SocketAddr = if v4 { "127.0.0.1:9" } else { "[::1]:9" }.parse().unwrap();
            apply(&s, index, &mut set, &own).unwrap();
            assert_eq!((set, now()), (0, 0), "{target}");
            apply(&s, index, &mut set, &to).unwrap();
            apply(&s, 0, &mut set, &to).unwrap();
            assert_eq!((set, now()), (0, 0), "{target}");
        }
    }
}
