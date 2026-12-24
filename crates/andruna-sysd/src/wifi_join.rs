//! Wi-Fi networks joined for apps (ADR 0267): what `andruna-wifi` needs of
//! sysd. The question goes through the dialog queue, the state to the
//! network monitor, and the watcher is this program again
//! (`--settle-wifi`): it waits for the end of its standard input, which is
//! sysd's end however sysd ends, and then puts the PC back on its own
//! network if sysd did not.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use andruna_ipc::{DialogBody, WifiJoinDialog, WifiNetwork, choice};
use andruna_wifi::journal::Journal;
use andruna_wifi::profile::Kind;
use andruna_wifi::radio::Radio;
use andruna_wifi::service::Hooks;
use andruna_wifi::session::{Held, Offer, Timing, put_back_alone};

use crate::Supervisor;
use crate::network::Joined;
use crate::{info, warn};

/// How often a question asks whether the app still wants its network.
const ASK_SLICE: Duration = Duration::from_millis(250);
/// The most networks shown in one question, the strongest.
const MAX_SHOWN: usize = 20;

/// Where the journal of the way back is, below the data root.
pub fn journal(root: &Path) -> Journal {
    Journal::new(root.join("system").join("wifi"))
}

/// Starts the process that puts the PC back when sysd is gone; it ends by
/// itself after the returned guard is dropped.
pub type StartWatcher = Arc<dyn Fn() -> io::Result<Box<dyn Send>> + Send + Sync>;

/// The Wi-Fi the PC has, or a test's.
#[derive(Clone)]
pub struct Parts {
    pub radio: Arc<dyn Radio>,
    pub watcher: StartWatcher,
    pub timing: Timing,
}

impl Parts {
    pub fn windows(root: &Path) -> Self {
        let root = root.to_path_buf();
        Self {
            radio: Arc::new(andruna_wifi::wlan::Wlan::default()),
            watcher: Arc::new(move || {
                let exe = std::env::current_exe()?;
                Ok(Box::new(start_watcher(&exe, &root)?) as Box<dyn Send>)
            }),
            timing: Timing::default(),
        }
    }
}

static DEFAULT: OnceLock<Parts> = OnceLock::new();

/// The Wi-Fi of this process's supervisors that are given none
/// ([`Supervisor::set_wifi`]), in place of the PC's. Tests call it first of
/// all, so that no system server they start reads the PC's own adapter.
pub fn set_default(parts: Parts) {
    let _ = DEFAULT.set(parts);
}

pub(crate) fn default_parts(root: &Path) -> Parts {
    DEFAULT
        .get()
        .cloned()
        .unwrap_or_else(|| Parts::windows(root))
}

/// A running watcher. Dropping it closes its standard input: it looks at
/// the journal and ends.
pub struct Watcher(Child);

impl Watcher {
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    /// Lets it go and waits for its end (tests).
    pub fn finish(mut self) -> io::Result<std::process::ExitStatus> {
        drop(self.0.stdin.take());
        self.0.wait()
    }
}

/// Starts `exe --settle-wifi --root <root>` and waits until it says that it
/// watches.
pub fn start_watcher(exe: &Path, root: &Path) -> io::Result<Watcher> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new(exe)
        .arg("--settle-wifi")
        .arg("--root")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let mut said = [0u8; 1];
    let ready = match child.stdout.take() {
        Some(mut o) => o.read_exact(&mut said),
        None => Err(io::ErrorKind::BrokenPipe.into()),
    };
    if let Err(e) = ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    Ok(Watcher(child))
}

/// `--settle-wifi`: see the module. The exit code says whether the PC is on
/// its own network.
pub fn watch(root: &Path) -> i32 {
    let mut out = io::stdout();
    if out.write_all(b".").and_then(|()| out.flush()).is_err() {
        return crate::EXIT_STARTUP_FAILED;
    }
    let mut sink = [0u8; 16];
    // Nothing is ever written: a read returns when sysd is gone, or when it
    // let go of this process.
    while matches!(io::stdin().read(&mut sink), Ok(n) if n > 0) {}
    match settle(root) {
        Ok(_) => crate::EXIT_OK,
        Err(_) => crate::EXIT_STARTUP_FAILED,
    }
}

/// Puts the PC back on its own network when a journal of `root` says that
/// it is not, and sysd does not have it in hand.
pub fn settle(root: &Path) -> Result<andruna_wifi::session::Back, String> {
    put_back_alone(
        &andruna_wifi::wlan::Wlan::default(),
        &journal(root),
        &Timing::default(),
    )
}

/// A network's name for the question. It comes from the air: characters
/// that could hide or reorder the question's text are shown as unknown ones.
pub fn shown_name(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid)
        .chars()
        .map(|c| match c {
            '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{061c}'
            | '\u{feff}' => char::REPLACEMENT_CHARACTER,
            c if c.is_control() => char::REPLACEMENT_CHARACTER,
            c => c,
        })
        .collect()
}

/// 0 to 4, as Android's signal bars.
fn bars(rssi: Option<i32>) -> u8 {
    match rssi {
        None => WifiNetwork::NOT_HEARD,
        Some(r) if r >= -55 => 4,
        Some(r) if r >= -66 => 3,
        Some(r) if r >= -77 => 2,
        Some(r) if r >= -88 => 1,
        Some(_) => 0,
    }
}

/// The question about `offers`.
pub fn question(offers: &[Offer], leaves: bool) -> DialogBody {
    DialogBody::WifiJoin(WifiJoinDialog {
        networks: offers
            .iter()
            .take(MAX_SHOWN)
            .map(|o| WifiNetwork {
                name: shown_name(&o.ssid),
                secured: o.kind != Kind::Open,
                bars: bars(o.rssi),
            })
            .collect(),
        leaves,
    })
}

pub struct SysdHooks {
    supervisor: Weak<Supervisor>,
    watcher: StartWatcher,
    running: Mutex<Option<Box<dyn Send>>>,
}

impl SysdHooks {
    pub fn new(supervisor: Weak<Supervisor>, watcher: StartWatcher) -> Arc<Self> {
        Arc::new(Self {
            supervisor,
            watcher,
            running: Mutex::new(None),
        })
    }

    fn keep(&self, w: Option<Box<dyn Send>>) {
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = w;
    }
}

impl Hooks for SysdHooks {
    fn watcher(&self) -> io::Result<()> {
        self.keep(Some((self.watcher)()?));
        Ok(())
    }

    fn runs(&self, package: &str) -> bool {
        let s = self.supervisor.upgrade();
        s.is_some_and(|s| s.is_running(package))
    }

    fn held(&self, held: Option<&Held>) {
        if held.is_none() {
            self.keep(None);
        }
        if let Some(h) = held {
            info!(
                "wifi_joined",
                package = h.package,
                ready = h.ready,
                shared = h.shared
            );
        } else {
            info!("wifi_own_network");
        }
        if let Some(s) = self.supervisor.upgrade() {
            s.network().set_joined(held.map(|h| Joined {
                adapter: h.adapter.clone(),
                id: h.id,
                package: h.package.clone(),
                shared: h.shared,
                ready: h.ready,
            }));
        }
    }

    fn ask(
        &self,
        package: &str,
        offers: &[Offer],
        leaves: bool,
        wanted: &dyn Fn() -> bool,
    ) -> Option<usize> {
        let s = self.supervisor.upgrade()?;
        let answer = s.dialogs().request_while(
            package,
            question(offers, leaves),
            crate::permissions::DIALOG_TIMEOUT,
            ASK_SLICE,
            wanted,
        );
        match answer {
            Ok(o) => usize::from(o.choice).checked_sub(usize::from(choice::wifi_network(0))),
            Err(e) => {
                warn!(
                    "wifi_question_failed",
                    package = package,
                    error = format!("{e:?}")
                );
                None
            }
        }
    }

    fn denied(&self, package: &str) {
        if let Some(s) = self.supervisor.upgrade() {
            s.settings_notice(package, "wifi_no_windows_location");
        }
    }

    fn log(&self, what: &str) {
        info!("wifi", what = what);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_air() {
        assert_eq!(shown_name(b"Lamp-1"), "Lamp-1");
        assert_eq!(shown_name("\u{5de}\u{5e0}".as_bytes()), "\u{5de}\u{5e0}");
        assert_eq!(shown_name(b"a\n\xffb"), "a\u{fffd}\u{fffd}b");
        assert_eq!(
            shown_name("Home\u{202e}?tuo\u{200b}".as_bytes()),
            "Home\u{fffd}?tuo\u{fffd}"
        );
    }

    #[test]
    fn questions() {
        let offer = |kind, rssi| Offer {
            ssid: b"x".to_vec(),
            bssids: vec![],
            kind,
            rssi,
        };
        let q = |o: &[Offer]| match question(o, true) {
            DialogBody::WifiJoin(d) => d
                .networks
                .iter()
                .map(|n| (n.secured, n.bars))
                .collect::<Vec<_>>(),
            _ => unreachable!(),
        };
        assert_eq!(
            q(&[
                offer(Kind::Open, Some(-40)),
                offer(Kind::Wpa2, Some(-70)),
                offer(Kind::Owe, Some(-99)),
                offer(Kind::Wpa3, None),
            ]),
            [(false, 4), (true, 2), (true, 0), (true, 255)]
        );
        assert_eq!(q(&vec![offer(Kind::Open, None); 300]).len(), MAX_SHOWN);
    }
}
