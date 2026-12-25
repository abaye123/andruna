//! Windows' media transport controls for an app's media session (ADR
//! 0133), end to end from an app (`tests/media-app`): a session that plays
//! "Andruna Song 1" by "Andruna" with artwork appears on the app's controls
//! (sysd's view of them, then Windows' own session list, the one
//! the media overlay and media keys use); Windows' pause and next buttons
//! reach the session's callback (onPause, onSkipToNext) and the controls
//! follow the session's new state and track.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.media";

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app's "media: " reports in sysd's log.
fn reports(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): media: ")? + "): media: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Windows' own list of media sessions (the media overlay's): the title,
/// artist and playback status of the session showing `title_prefix`, and
/// a way to press its buttons.
mod windows_sessions {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };

    pub fn manager() -> Option<Manager> {
        Manager::RequestAsync().ok()?.join().ok()
    }

    /// The session whose title starts with `prefix`, with its title,
    /// artist and whether it plays.
    pub fn find(m: &Manager, prefix: &str) -> Option<(Session, String, String, bool)> {
        let list = m.GetSessions().ok()?;
        for i in 0..list.Size().ok()? {
            let s = list.GetAt(i).ok()?;
            let Ok(p) = s.TryGetMediaPropertiesAsync().ok()?.join() else {
                continue;
            };
            let title = p.Title().map(|t| t.to_string()).unwrap_or_default();
            if title.starts_with(prefix) {
                let artist = p.Artist().map(|t| t.to_string()).unwrap_or_default();
                let playing = s
                    .GetPlaybackInfo()
                    .and_then(|i| i.PlaybackStatus())
                    .is_ok_and(|st| st == Status::Playing);
                return Some((s, title, artist, playing));
            }
        }
        None
    }

    pub fn pause(s: &Session) -> bool {
        s.TryPauseAsync()
            .ok()
            .and_then(|o| o.join().ok())
            .unwrap_or(false)
    }

    pub fn next(s: &Session) -> bool {
        s.TrySkipNextAsync()
            .ok()
            .and_then(|o| o.join().ok())
            .unwrap_or(false)
    }
}

#[test]
fn a_playing_session_shows_in_windows_media_controls() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
        Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
        None => ServiceManagerConfig::in_system_root(
            std::env::var_os("ANDRUNA_ELF")
                .map(PathBuf::from)
                .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
            &system,
        ),
    };
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-media-controls-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.media-controls.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        InputServices::start(
            &binder,
            &cfg,
            &root.join("inputd-root"),
            &InputSetup::current(),
        )
        .expect("andruna_inputd starts")
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\media-app\media.apk");
    store.install(&[apk]).expect("install");

    let t = Instant::now();
    supervisor.start(PACKAGE).expect("start");
    wait_for("the app's session plays", 180, || {
        reports(&log).iter().any(|l| l == "playing").then_some(())
    });
    // sysd's controls: the session's state, metadata and artwork.
    let shown = wait_for("sysd shows the session", 30, || {
        supervisor
            .media()
            .shown(PACKAGE)
            .filter(|s| s.art.is_some() && !s.title.is_empty())
    });
    assert_eq!(shown.state, 3, "playing");
    assert_eq!(
        (
            shown.title.as_str(),
            shown.artist.as_str(),
            shown.album.as_str()
        ),
        ("Andruna Song 1", "Andruna", "Tests")
    );
    assert_eq!(shown.duration_ms, 180_000);
    let art = shown.art.as_deref().unwrap();
    assert_eq!(&art[..8], b"\x89PNG\r\n\x1a\n", "the artwork is a PNG");
    println!(
        "media controls: start to shown {:.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );

    // Windows' own session list: what the media overlay and the keyboard's
    // media keys act on.
    let Some(manager) = windows_sessions::manager() else {
        // Part of Windows, not of the build: absent on some servers.
        eprintln!("skipped: Windows' media session manager is not available");
        return;
    };
    let (session, _, artist, playing) = wait_for("Windows lists the session", 30, || {
        windows_sessions::find(&manager, "Andruna Song 1")
    });
    assert_eq!(artist, "Andruna");
    // Windows names the app, not sysd, beside the controls.
    assert_eq!(
        session.SourceAppUserModelId().unwrap().to_string(),
        "Andruna.App.org.andruna.media"
    );
    assert!(playing, "Windows sees it playing");

    // Pause from Windows: the session's onPause, then Windows sees it paused.
    let t = Instant::now();
    assert!(windows_sessions::pause(&session), "Windows sent pause");
    wait_for("the session got pause", 10, || {
        reports(&log).iter().any(|l| l == "pause").then_some(())
    });
    wait_for("Windows sees the session paused", 10, || {
        windows_sessions::find(&manager, "Andruna Song 1").filter(|s| !s.3)
    });
    println!(
        "media controls: Windows' pause to the session paused {:.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );

    // Next from Windows: onSkipToNext, the next track shown.
    assert!(windows_sessions::next(&session), "Windows sent next");
    wait_for("the session got next", 10, || {
        reports(&log).iter().any(|l| l == "next").then_some(())
    });
    wait_for("Windows shows the next track", 10, || {
        windows_sessions::find(&manager, "Andruna Song 2").filter(|s| s.3)
    });

    // The app ends: the session leaves the controls.
    supervisor.stop(PACKAGE).expect("stop");
    wait_for("the controls are taken away", 30, || {
        supervisor.media().shown(PACKAGE).is_none().then_some(())
    });

    supervisor.shutdown();
    // What plays is nobody's business: the log goes into problem reports.
    // The app may print what it likes.
    let text = std::fs::read_to_string(&log).unwrap();
    let ours: Vec<&str> = text
        .lines()
        .filter(|l| !(l.contains("event=app_output") && l.contains(&format!("package={PACKAGE} "))))
        .collect();
    for kind in [
        "@andruna media-session ",
        "@andruna media-art ",
        "event=media_controls_shown",
    ] {
        assert!(ours.iter().any(|l| l.contains(kind)), "no line `{kind}`");
    }
    for l in ours {
        // The title, the artist and the album, and each in base64, and the
        // start of a PNG in base64.
        for secret in [
            "Andruna Song",
            "QW5kcnVuYSBTb25n",
            "QW5kcnVuYQ==",
            "VGVzdHM=",
            "iVBORw0KGgo",
        ] {
            assert!(!l.contains(secret), "`{secret}` in the log: {l}");
        }
    }
    drop(_inputd);
    drop(sm);
}
