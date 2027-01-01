//! Classic Bluetooth (ADR 0268): what sysd needs of the radio for
//! discovery, pairing and RFCOMM. [`crate::win::Windows`] is this PC's;
//! tests bring their own devices.

use std::sync::Arc;

use crate::sdp::Uuid;
use crate::{Adapter, Bonded, Result};

/// A device in range that is not paired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub address: u64,
    pub name: String,
    pub class_of_device: u32,
    pub rssi: Option<i16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Found(Found),
    /// It ended; nothing follows.
    Done,
}

/// What a socket connects to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The channel that the device's service record names.
    Service(Uuid),
    /// An RFCOMM channel, 1 to 30.
    Channel(u8),
}

/// A service that waits for connections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// What other devices look for; `None` for a channel without a record.
    pub service: Option<Uuid>,
    pub name: String,
    /// `None`: any that is free.
    pub channel: Option<u8>,
    /// Only for paired devices, encrypted.
    pub secure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The radio is off or gone.
    Off,
    /// The device refused, or it is not paired and the socket asks for that.
    Security,
    /// The device has no such service, does not answer or is out of range;
    /// Windows' error, or 0 after our own wait.
    Unreachable(i32),
    /// Nobody wants it any more.
    Cancelled,
    /// The channel is in use, or there are too many.
    Busy,
    Other(i32),
}

/// A connection. Its calls come from two threads.
pub trait Link: Send + Sync {
    /// The other device's address.
    fn peer(&self) -> u64;
    /// The RFCOMM channel.
    fn channel(&self) -> u8;
    /// Waits for data; 0 at the end. `into` is not empty.
    fn recv(&self, into: &mut [u8]) -> std::io::Result<usize>;
    /// Sends all of it. While the device takes nothing it asks `go_on` now
    /// and then, and fails when that says no.
    fn send(&self, data: &[u8], go_on: &dyn Fn() -> bool) -> std::io::Result<()>;
    /// Ends it: what was sent still goes out, a `send` fails and a `recv`
    /// returns, at the latest after a moment.
    fn end(&self);
}

/// A service that is offered until this is dropped.
pub trait Listener: Send + Sync {
    fn channel(&self) -> u8;
    /// Waits for the next connection, for as long as `wanted` says so.
    fn accept(&self, wanted: &dyn Fn() -> bool) -> std::result::Result<Arc<dyn Link>, Fail>;
}

pub trait Classic: Send + Sync {
    /// Whether this is the PC's radio, whose changes Windows tells.
    fn is_pc(&self) -> bool {
        false
    }
    fn adapter(&self) -> Result<Option<Adapter>>;
    fn bonded(&self) -> Result<Vec<Bonded>>;
    /// Looks for devices until it is through or the guard is dropped, which
    /// does not wait. `sink` hears on another thread, [`Discovery::Done`]
    /// last.
    fn discover(&self, sink: Box<dyn Fn(Discovery) + Send + Sync>) -> Result<Box<dyn Send>>;
    /// Pairs with a device, for which Windows asks the user. Waits for the
    /// answer; whether they are paired now.
    fn pair(&self, address: u64) -> Result<bool>;
    /// The services of a device: what Windows knows of a paired one, or,
    /// `fresh`, what the device answers now, which takes seconds.
    fn services(&self, address: u64, fresh: bool) -> Result<Vec<Uuid>>;
    /// Connects a socket, for as long as `wanted` says so.
    fn connect(
        &self,
        address: u64,
        target: Target,
        secure: bool,
        wanted: &dyn Fn() -> bool,
    ) -> std::result::Result<Arc<dyn Link>, Fail>;
    fn listen(&self, offer: &Offer) -> std::result::Result<Box<dyn Listener>, Fail>;
}
