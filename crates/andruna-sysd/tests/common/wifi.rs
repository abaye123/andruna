//! A synthetic Wi-Fi adapter whose radio is what a test says (ADR 0267). It
//! hears nothing and joins nothing; `wifi_app.rs` has one with an air.

use std::sync::{Arc, Mutex, MutexGuard};

use andruna_sysd::wifi_join::Parts;
use andruna_wifi::radio::{
    AccessPoint, Adapter, AdapterId, Connection, Error, Join, Listener, Notice, Radio, Result,
};
use andruna_wifi::session::Timing;

/// What Windows' Wi-Fi service says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Air {
    #[default]
    NoAdapter,
    Off,
    /// The radio is on, the adapter on no network.
    On,
    Connected,
    /// The service does not answer.
    Silent,
}

#[derive(Default)]
struct State {
    air: Air,
    listeners: Vec<Listener>,
}

#[derive(Clone, Default)]
pub struct PlayedRadio(Arc<Mutex<State>>);

impl PlayedRadio {
    pub fn new(air: Air) -> Self {
        let r = Self::default();
        r.state().air = air;
        r
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The radio changes, and Windows says so.
    pub fn set(&self, air: Air) {
        let listeners = {
            let mut s = self.state();
            s.air = air;
            s.listeners.clone()
        };
        for l in listeners {
            l(Notice::Changed);
        }
    }

    /// For [`andruna_sysd::Supervisor::set_wifi`]. Nothing can be joined.
    pub fn parts(&self) -> Parts {
        Parts {
            radio: Arc::new(self.clone()),
            watcher: Arc::new(|| Err(std::io::ErrorKind::Unsupported.into())),
            timing: Timing::default(),
        }
    }
}

impl Radio for PlayedRadio {
    fn adapters(&self) -> Result<Vec<Adapter>> {
        let air = self.state().air;
        match air {
            Air::NoAdapter => Ok(vec![]),
            // ERROR_SERVICE_NOT_ACTIVE
            Air::Silent => Err(Error::Other(1062)),
            Air::Off | Air::On | Air::Connected => Ok(vec![Adapter {
                id: "{A}".into(),
                radio_on: air != Air::Off,
                connected: air == Air::Connected,
            }]),
        }
    }
    fn consent(&self) -> bool {
        false
    }
    fn current(&self, _: &AdapterId) -> Result<Option<Connection>> {
        Err(Error::Denied)
    }
    fn scan(&self, _: &AdapterId) -> Result<()> {
        Err(Error::Denied)
    }
    fn access_points(&self, _: &AdapterId) -> Result<Vec<AccessPoint>> {
        Err(Error::Denied)
    }
    fn has_profile(&self, _: &AdapterId, _: &str) -> Result<bool> {
        Ok(false)
    }
    fn own_profiles(&self, _: &AdapterId) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn watch(&self, listener: Listener) -> Result<Box<dyn Send>> {
        self.state().listeners.push(listener);
        Ok(Box::new(()))
    }
    fn join(&self, _: &AdapterId, _: &Join) -> Result<()> {
        Err(Error::Denied)
    }
    fn rejoin(&self, _: &AdapterId, _: &str) -> Result<()> {
        Err(Error::Denied)
    }
    fn leave(&self, _: &AdapterId) -> Result<()> {
        Err(Error::Denied)
    }
    fn delete_own_profile(&self, _: &AdapterId, _: &str) -> Result<()> {
        Err(Error::Denied)
    }
}
