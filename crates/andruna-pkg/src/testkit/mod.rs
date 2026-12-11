//! Test support: builders for zip archives, binary XML, resource tables
//! and signed APKs, and a disk that does not answer. Compiled only with the
//! `testkit` feature, which this crate's tests and andruna-sysd's tests
//! enable; shipped code never uses it.

pub mod apk;
pub mod arscw;
pub mod axmlw;
pub mod disk;
pub mod protow;
pub mod sign;
pub mod zipw;
