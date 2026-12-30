//! `andruna-bt`: what this PC's Bluetooth offers, through the same calls
//! sysd makes (ADR 0135).
//!
//! - `adapter`: the radio (present, on, address, LE and classic support).
//! - `bonded`: the devices paired with Windows, their audio profiles and
//!   the services Windows knows of them; none of them is asked.
//! - `scan [--ms N]`: LE advertisements for N ms (default 5000), one line
//!   per address with its RSSI and AD structures.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_bluetooth::classic::Classic;
use andruna_bluetooth::sdp::uuid32;
use andruna_bluetooth::win::Windows;
use andruna_bluetooth::{Advertisement, Bonded, Scanner, adapter, bonded, format_address};

/// The 16 bits of the classic services that have such a number.
fn services(b: &Bonded) -> Vec<u16> {
    if b.low_energy {
        return Vec::new();
    }
    let all = Windows.services(b.address, false).unwrap_or_default();
    all.into_iter()
        .filter(|u| uuid32((u >> 96) as u32) == *u)
        .map(|u| (u >> 96) as u16)
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ms = args
        .iter()
        .position(|a| a == "--ms")
        .and_then(|i| args.get(i + 1)?.parse().ok())
        .unwrap_or(5000u64);
    let code = match args.first().map(String::as_str) {
        Some("adapter") => match adapter() {
            Ok(Some(a)) => {
                println!(
                    "adapter on={} found={} address={} le={} classic={} central={} peripheral={} max_adv={} radio={:?}",
                    a.on,
                    andruna_bluetooth::radio_found(),
                    format_address(a.address),
                    a.low_energy,
                    a.classic,
                    a.central,
                    a.peripheral,
                    a.max_advertisement_len,
                    a.radio_name
                );
                0
            }
            Ok(None) => {
                println!("no adapter");
                0
            }
            Err(e) => {
                eprintln!("adapter: {e}");
                1
            }
        },
        Some("bonded") => match bonded() {
            Ok(list) => {
                for b in list {
                    println!(
                        "{} le={} class={:#08x} connected={} audio={:#x} services={:x?} {:?}",
                        format_address(b.address),
                        b.low_energy,
                        b.class_of_device,
                        b.connected,
                        b.audio,
                        services(&b),
                        b.name
                    );
                }
                0
            }
            Err(e) => {
                eprintln!("bonded: {e}");
                1
            }
        },
        Some("scan") => {
            let seen: Arc<Mutex<BTreeMap<u64, (Advertisement, u32)>>> = Arc::default();
            let s2 = seen.clone();
            match Scanner::start(move |a| {
                let mut m = s2.lock().unwrap();
                let n = m.get(&a.address).map_or(0, |(_, n)| *n) + 1;
                m.insert(a.address, (a, n));
            }) {
                Ok(scanner) => {
                    std::thread::sleep(Duration::from_millis(ms));
                    drop(scanner);
                    let m = seen.lock().unwrap();
                    println!("{} devices in {ms} ms", m.len());
                    for (a, n) in m.values() {
                        println!(
                            "{} random={} rssi={} connectable={} seen={} record={}",
                            format_address(a.address),
                            a.random,
                            a.rssi,
                            a.connectable,
                            n,
                            a.record
                                .iter()
                                .map(|b| format!("{b:02x}"))
                                .collect::<String>()
                        );
                    }
                    0
                }
                Err(e) => {
                    eprintln!("scan: {e}");
                    1
                }
            }
        }
        Some("gatt") => {
            let addr = args
                .get(1)
                .and_then(|a| andruna_bluetooth::parse_address(a));
            let random = args.iter().any(|a| a == "--random");
            match addr {
                None => {
                    eprintln!("gatt: give an address AA:BB:CC:DD:EE:FF");
                    2
                }
                Some(addr) => gatt(addr, random, ms),
            }
        }
        _ => {
            eprintln!(
                "usage: andruna-bt adapter | bonded | scan [--ms N] | gatt <address> [--random] [--ms N]"
            );
            2
        }
    };
    std::process::exit(code);
}

/// Connects, discovers and reads every readable characteristic; turns on
/// the notifications of those that notify and listens for `ms`.
fn gatt(address: u64, random: bool, ms: u64) -> i32 {
    use andruna_bluetooth::gatt::{CCCD, Client, Event};
    let c = match Client::connect(address, random, |e| match e {
        Event::Connected(c) => println!("connected={c}"),
        Event::Value { handle, value } => println!("notify {handle} {value:02x?}"),
    }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gatt: {e}");
            return 1;
        }
    };
    let services = match c.discover() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("gatt: {e}");
            return 1;
        }
    };
    println!(
        "connected={} mtu={} services={}",
        c.connected(),
        c.mtu(),
        services.len()
    );
    for s in &services {
        println!("service {} handle={}", s.uuid, s.handle);
        for ch in &s.characteristics {
            let read = if ch.properties & 0x02 != 0 {
                match c.read(ch.handle) {
                    Ok((st, v)) => format!(" read status={st} value={v:02x?}"),
                    Err(e) => format!(" read error {e}"),
                }
            } else {
                String::new()
            };
            println!(
                "  characteristic {} handle={} properties={:#04x}{read}",
                ch.uuid, ch.handle, ch.properties
            );
            for d in &ch.descriptors {
                println!("    descriptor {} handle={}", d.uuid, d.handle);
                if d.uuid == CCCD && ch.properties & 0x10 != 0 {
                    println!(
                        "    notifications on: status {:?}",
                        c.write(d.handle, &[1, 0], true)
                    );
                }
            }
        }
    }
    std::thread::sleep(Duration::from_millis(ms));
    0
}
