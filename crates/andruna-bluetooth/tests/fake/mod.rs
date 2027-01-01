//! A radio made up for tests, with devices around it whose services answer
//! in this process. Used by this crate's tests and by sysd's.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use andruna_bluetooth::classic::{Classic, Discovery, Fail, Found, Link, Listener, Offer, Target};
use andruna_bluetooth::sdp::Uuid;
use andruna_bluetooth::{Adapter, Bonded, Result};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Way {
    bytes: VecDeque<u8>,
    ended: bool,
    /// Its reader takes nothing now.
    full: bool,
}

type Side = Arc<(Mutex<Way>, Condvar)>;

/// One end of a connection in memory.
pub struct Wire {
    peer: u64,
    channel: u8,
    inward: Side,
    outward: Side,
}

/// A connection: the PC's end and the end of the device at `address`.
pub fn wires(address: u64, channel: u8) -> (Arc<Wire>, Arc<Wire>) {
    let (a, b) = (Side::default(), Side::default());
    let end = |peer, inward: &Side, outward: &Side| {
        Arc::new(Wire {
            peer,
            channel,
            inward: inward.clone(),
            outward: outward.clone(),
        })
    };
    (end(address, &a, &b), end(0, &b, &a))
}

impl Wire {
    /// Takes no data from the other side, as a printer without paper.
    #[allow(dead_code, reason = "only some of the tests that share this use it")]
    pub fn hold(&self, yes: bool) {
        lock(&self.inward.0).full = yes;
        self.inward.1.notify_all();
    }

    /// [`Link::send`] of a device, which waits for as long as it takes.
    pub fn say(&self, data: &[u8]) -> std::io::Result<()> {
        self.send(data, &|| true)
    }
}

impl Link for Wire {
    fn peer(&self) -> u64 {
        self.peer
    }

    fn channel(&self) -> u8 {
        self.channel
    }

    fn recv(&self, into: &mut [u8]) -> std::io::Result<usize> {
        let mut w = lock(&self.inward.0);
        loop {
            if !w.bytes.is_empty() {
                let n = into.len().min(w.bytes.len());
                for (to, b) in into.iter_mut().zip(w.bytes.drain(..n)) {
                    *to = b;
                }
                return Ok(n);
            }
            if w.ended {
                return Ok(0);
            }
            w = self.inward.1.wait(w).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn send(&self, data: &[u8], go_on: &dyn Fn() -> bool) -> std::io::Result<()> {
        let mut w = lock(&self.outward.0);
        loop {
            if w.ended {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            if !w.full {
                break;
            }
            drop(w);
            std::thread::sleep(Duration::from_millis(5));
            if !go_on() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            w = lock(&self.outward.0);
        }
        w.bytes.extend(data);
        self.outward.1.notify_all();
        Ok(())
    }

    fn end(&self) {
        for side in [&self.inward, &self.outward] {
            lock(&side.0).ended = true;
            side.1.notify_all();
        }
    }
}

type Serve = Arc<dyn Fn(Arc<Wire>) + Send + Sync>;

#[derive(Default)]
struct State {
    on: bool,
    /// Turned on once its state was read.
    late: bool,
    bonded: Vec<Bonded>,
    around: Vec<Found>,
    services: HashMap<u64, Vec<(Uuid, u8, Serve)>>,
    /// The user's answer to Windows' pairing window.
    accept: bool,
    asked: Vec<u64>,
    offers: Vec<(Offer, u8, Arc<Waiting>)>,
}

#[derive(Default)]
struct Waiting(Mutex<VecDeque<Arc<Wire>>>);

#[derive(Clone, Default)]
pub struct Radio(Arc<Mutex<State>>);

/// Sends back what it gets.
pub fn echo(w: Arc<Wire>) {
    let mut b = [0; 4096];
    while let Ok(n @ 1..) = w.recv(&mut b) {
        if w.say(&b[..n]).is_err() {
            break;
        }
    }
}

impl Radio {
    pub fn on() -> Self {
        let r = Self::default();
        r.switch(true);
        r
    }

    /// Off, and turned on by the user as soon as somebody read that.
    pub fn turned_on_later() -> Self {
        let r = Self::default();
        lock(&r.0).late = true;
        r
    }

    pub fn switch(&self, on: bool) {
        lock(&self.0).on = on;
    }

    /// A device in range; paired with Windows or not.
    pub fn device(&self, address: u64, name: &str, class_of_device: u32, paired: bool, audio: u8) {
        let mut s = lock(&self.0);
        if paired {
            s.bonded.push(Bonded {
                address,
                name: name.into(),
                low_energy: false,
                class_of_device,
                connected: false,
                audio,
            });
        } else {
            s.around.push(Found {
                address,
                name: name.into(),
                class_of_device,
                rssi: Some(-55),
            });
        }
    }

    /// A service of a device: `serve` runs for each connection.
    pub fn service(
        &self,
        address: u64,
        uuid: Uuid,
        channel: u8,
        serve: impl Fn(Arc<Wire>) + Send + Sync + 'static,
    ) {
        let mut s = lock(&self.0);
        let l = s.services.entry(address).or_default();
        l.push((uuid, channel, Arc::new(serve)));
    }

    /// The user answers Windows' pairing window like this from now on.
    pub fn accept_pairing(&self, yes: bool) {
        lock(&self.0).accept = yes;
    }

    pub fn asked(&self) -> Vec<u64> {
        lock(&self.0).asked.clone()
    }

    /// The services that other devices see here.
    pub fn offers(&self) -> Vec<Offer> {
        lock(&self.0).offers.iter().map(|o| o.0.clone()).collect()
    }

    /// The device at `address` connects to a service here; its end.
    pub fn arrive(&self, address: u64, service: Uuid) -> Option<Arc<Wire>> {
        let s = lock(&self.0);
        let (_, channel, waiting) = s.offers.iter().find(|o| o.0.service == Some(service))?;
        let (here, there) = wires(address, *channel);
        lock(&waiting.0).push_back(here);
        Some(there)
    }
}

struct Offered {
    radio: Radio,
    channel: u8,
    waiting: Arc<Waiting>,
}

impl Listener for Offered {
    fn channel(&self) -> u8 {
        self.channel
    }

    fn accept(&self, wanted: &dyn Fn() -> bool) -> std::result::Result<Arc<dyn Link>, Fail> {
        while wanted() {
            if let Some(w) = lock(&self.waiting.0).pop_front() {
                return Ok(w);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(Fail::Cancelled)
    }
}

impl Drop for Offered {
    fn drop(&mut self) {
        let mut s = lock(&self.radio.0);
        s.offers.retain(|o| !Arc::ptr_eq(&o.2, &self.waiting));
    }
}

impl Classic for Radio {
    fn adapter(&self) -> Result<Option<Adapter>> {
        let mut s = lock(&self.0);
        let on = s.on;
        s.on |= std::mem::take(&mut s.late);
        drop(s);
        Ok(Some(Adapter {
            on,
            address: 0x0200_0000_0001,
            radio_name: "Bluetooth".into(),
            low_energy: true,
            classic: true,
            central: true,
            peripheral: false,
            max_advertisement_len: 31,
        }))
    }

    fn bonded(&self) -> Result<Vec<Bonded>> {
        Ok(lock(&self.0).bonded.clone())
    }

    fn discover(&self, sink: Box<dyn Fn(Discovery) + Send + Sync>) -> Result<Box<dyn Send>> {
        let around = lock(&self.0).around.clone();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            for f in around {
                sink(Discovery::Found(f));
            }
            // As long as the guard, or a second.
            let _ = stopped.recv_timeout(Duration::from_secs(1));
            sink(Discovery::Done);
        });
        Ok(Box::new(stop))
    }

    fn pair(&self, address: u64) -> Result<bool> {
        std::thread::sleep(Duration::from_millis(200));
        let mut s = lock(&self.0);
        s.asked.push(address);
        let i = s.around.iter().position(|f| f.address == address);
        let (true, Some(i)) = (s.accept, i) else {
            return Ok(false);
        };
        let f = s.around.remove(i);
        s.bonded.push(Bonded {
            address,
            name: f.name,
            low_energy: false,
            class_of_device: f.class_of_device,
            connected: false,
            audio: 0,
        });
        Ok(true)
    }

    fn services(&self, address: u64, _fresh: bool) -> Result<Vec<Uuid>> {
        let s = lock(&self.0);
        let l = s.services.get(&address);
        Ok(l.map(|l| l.iter().map(|x| x.0).collect())
            .unwrap_or_default())
    }

    fn connect(
        &self,
        address: u64,
        target: Target,
        secure: bool,
        wanted: &dyn Fn() -> bool,
    ) -> std::result::Result<Arc<dyn Link>, Fail> {
        let service = {
            let s = lock(&self.0);
            if !s.on {
                return Err(Fail::Off);
            }
            if secure && !s.bonded.iter().any(|b| b.address == address) {
                return Err(Fail::Security);
            }
            s.services.get(&address).map(|l| {
                l.iter()
                    .find(|x| match target {
                        Target::Service(u) => x.0 == u,
                        Target::Channel(c) => x.1 == c,
                    })
                    .map(|x| (x.1, x.2.clone()))
            })
        };
        match service {
            Some(Some((channel, serve))) => {
                let (here, there) = wires(address, channel);
                std::thread::spawn(move || {
                    serve(there.clone());
                    there.end();
                });
                Ok(here)
            }
            Some(None) => Err(Fail::Unreachable(0)),
            // Out of range: it does not answer.
            None => {
                while wanted() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(Fail::Cancelled)
            }
        }
    }

    fn listen(&self, offer: &Offer) -> std::result::Result<Box<dyn Listener>, Fail> {
        let mut s = lock(&self.0);
        if !s.on {
            return Err(Fail::Off);
        }
        let used = |c: u8| s.offers.iter().any(|o| o.1 == c);
        let channel = match offer.channel {
            Some(c) if used(c) => return Err(Fail::Busy),
            Some(c) => c,
            None => (1..=30).find(|c| !used(*c)).ok_or(Fail::Busy)?,
        };
        let waiting = Arc::new(Waiting::default());
        s.offers.push((offer.clone(), channel, waiting.clone()));
        drop(s);
        Ok(Box::new(Offered {
            radio: self.clone(),
            channel,
            waiting,
        }))
    }
}
