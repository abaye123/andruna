//! Network service discovery for Android's `NsdManager` (ADR 0212).
//!
//! The system server's NsdService asks sysd, through the broker channel,
//! to browse, resolve and register DNS-SD services; sysd does it on
//! Windows' DNS-SD API, so the PC's one mDNS responder (the DNS Client
//! service) answers and asks for every app: no app or Andruna process
//! binds UDP port 5353, and Windows' firewall rules for its responder
//! apply unchanged.
//!
//! - [`records`]: service types, instance names and TXT attributes between
//!   Android's forms and DNS-SD's.
//! - [`wire`]: the messages between the system server and sysd.
//! - [`dnssd`]: Windows' API.
//! - [`service`]: sysd's service of one broker channel.

pub mod dnssd;
pub mod records;
pub mod service;
pub mod wire;
