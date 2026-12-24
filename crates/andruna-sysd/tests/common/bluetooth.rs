//! A PC without a Bluetooth radio (ADR 0268). `bluetooth_classic.rs` has a
//! radio with devices.

use std::sync::Arc;

use andruna_bluetooth::classic::{Classic, Discovery, Fail, Link, Listener, Offer, Target};
use andruna_bluetooth::sdp::Uuid;
use andruna_bluetooth::{Adapter, Bonded, Error, Result};

pub struct NoRadio;

fn none() -> Error {
    Error("no radio".into())
}

impl Classic for NoRadio {
    fn adapter(&self) -> Result<Option<Adapter>> {
        Ok(None)
    }
    fn bonded(&self) -> Result<Vec<Bonded>> {
        Ok(vec![])
    }
    fn discover(&self, _: Box<dyn Fn(Discovery) + Send + Sync>) -> Result<Box<dyn Send>> {
        Err(none())
    }
    fn pair(&self, _: u64) -> Result<bool> {
        Err(none())
    }
    fn services(&self, _: u64, _: bool) -> Result<Vec<Uuid>> {
        Err(none())
    }
    fn connect(
        &self,
        _: u64,
        _: Target,
        _: bool,
        _: &dyn Fn() -> bool,
    ) -> std::result::Result<Arc<dyn Link>, Fail> {
        Err(Fail::Off)
    }
    fn listen(&self, _: &Offer) -> std::result::Result<Box<dyn Listener>, Fail> {
        Err(Fail::Off)
    }
}
