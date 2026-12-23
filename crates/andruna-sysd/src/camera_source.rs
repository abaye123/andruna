//! An image the user chooses in place of a camera (ADR 0175): sysd's side
//! of andruna-media's [`ImageSource`].
//!
//! The setting is `system\camera-settings.txt`, written by the manager
//! (Settings, Camera section) and read by sysd at every camera use. UTF-8
//! `key=value` lines:
//!
//! ```text
//! image_in_place=yes|no   the user may choose an image file in place of
//!                         a camera (no: the default)
//! ```
//!
//! A missing or unreadable file, an unknown key or value: off. While it is
//! on, each app process lists one more camera, "Andruna image", and the
//! first start of one of the PC's cameras (not its open) asks the user (a
//! camera source dialog, through the manager): "Use the camera", "Choose
//! an image" or "Cancel". "Choose an image", and the first start of
//! "Andruna image", shows Windows' file picker (through the manager,
//! outside the app's container). sysd reads the chosen file itself: the
//! app never gets its path. A file larger than 32 MiB, one that is not an
//! image, and one inside Andruna's data folder (the apps' own files) are
//! refused, as if the user cancelled.
//!
//! The chosen image is then shown in the manager's framing window (ADR
//! 0252): the user zooms, moves and turns it, and the app gets that part.
//! The window shows a JPEG made for it in `system\framing`, gone with the
//! window.
//!
//! The question and the picker belong to the app process that opened the
//! camera: when it ends (the user closed its window), sysd withdraws them
//! ([`crate::dialogs::Dialogs::withdraw`]) and the manager closes them, so
//! a later start of the app does not find them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use andruna_ipc::{
    CameraSourceDialog, DialogBody, FilePickerDialog, FrameImageDialog, PickerMode, choice,
};
use andruna_media::camera_image::{self, Framing, Image};
use andruna_media::camera_remote::{Choice, ImageSource};

use crate::dialogs::Dialogs;
use crate::{info, warn};

/// The settings file in `system\`.
pub const SETTINGS_FILE: &str = "camera-settings.txt";

/// How long the question waits for the user.
const ASK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The image files the picker offers.
const PATTERNS: [&str; 10] = [
    "*.jpg", "*.jpeg", "*.png", "*.bmp", "*.gif", "*.webp", "*.heic", "*.heif", "*.tif", "*.tiff",
];

/// Whether `text` (the settings file) turns the image in place of a camera
/// on.
pub fn parse_image_in_place(text: &str) -> bool {
    let mut on = false;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == "image_in_place"
        {
            on = v.trim() == "yes";
        }
    }
    on
}

/// Whether the user allows an image in place of a camera, per the
/// settings file in `system` (`%LOCALAPPDATA%\Andruna\system`).
pub fn image_in_place(system: &Path) -> bool {
    fs::read_to_string(system.join(SETTINGS_FILE)).is_ok_and(|t| parse_image_in_place(&t))
}

/// Why a chosen file was not used.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Inside Andruna's data folder.
    AppData,
    /// Larger than [`camera_image::MAX_FILE_BYTES`].
    TooLarge,
    /// Not an image WIC reads.
    NotAnImage,
    /// Not readable.
    Unreadable,
}

/// Reads and decodes the image at `path` the user chose, refusing a file
/// inside `data_root` (`%LOCALAPPDATA%\Andruna`), a file larger than 32
/// MiB, and a file that is not an image.
pub fn read_image(path: &Path, data_root: &Path) -> Result<Image, Refused> {
    let real = fs::canonicalize(path).map_err(|_| Refused::Unreadable)?;
    if let Ok(root) = fs::canonicalize(data_root)
        && real.starts_with(&root)
    {
        return Err(Refused::AppData);
    }
    let meta = fs::metadata(&real).map_err(|_| Refused::Unreadable)?;
    if !meta.is_file() {
        return Err(Refused::Unreadable);
    }
    if meta.len() > camera_image::MAX_FILE_BYTES {
        return Err(Refused::TooLarge);
    }
    let bytes = read_at_most(&real, camera_image::MAX_FILE_BYTES).map_err(|e| {
        if e.kind() == io::ErrorKind::FileTooLarge {
            Refused::TooLarge
        } else {
            Refused::Unreadable
        }
    })?;
    camera_image::decode(&bytes).map_err(|e| {
        if e == andruna_media::errno::EFBIG {
            Refused::TooLarge
        } else {
            Refused::NotAnImage
        }
    })
}

/// The file's bytes, at most `max` (the file may grow after its size was
/// read).
fn read_at_most(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut v = Vec::new();
    fs::File::open(path)?.take(max + 1).read_to_end(&mut v)?;
    if v.len() as u64 > max {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(v)
}

/// The longest side of what the framing window shows.
const PREVIEW_SIDE: u32 = 2048;

/// The folder of the framing windows' images in `system`.
const FRAMING_DIR: &str = "framing";

/// Removes what an earlier sysd left when it ended with a framing window
/// open.
pub fn clean(system: &Path) {
    let _ = fs::remove_dir_all(system.join(FRAMING_DIR));
}

/// A file that ends with this value.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The user's image in place of a camera for one app process.
pub struct UserImages {
    package: String,
    /// `%LOCALAPPDATA%\Andruna`.
    root: PathBuf,
    dialogs: Arc<Dialogs>,
}

impl UserImages {
    pub fn new(package: String, root: PathBuf, dialogs: Arc<Dialogs>) -> Self {
        Self {
            package,
            root,
            dialogs,
        }
    }

    fn on(&self) -> bool {
        image_in_place(&self.root.join("system"))
    }

    /// `img` as the user frames it for frames of the size `frame` (0 by 0:
    /// for a picture of any shape); `None` when they closed the window.
    fn framed(&self, img: Image, frame: (u32, u32)) -> Option<Image> {
        let shown = match self.preview(&img) {
            Ok(f) => f,
            // The image itself is fine: the app gets all of it.
            Err(e) => {
                warn!("camera_image_not_framed", package = self.package, error = e);
                return Some(img);
            }
        };
        let body = DialogBody::FrameImage(FrameImageDialog {
            path: shown.0.display().to_string(),
            width: frame.0,
            height: frame.1,
        });
        let answer = self.dialogs.request(&self.package, body, ASK_TIMEOUT);
        let framing = match &answer {
            Ok(o) if o.choice == choice::PICKED => o.paths.first().and_then(|t| Framing::parse(t)),
            _ => None,
        };
        info!(
            "camera_image_framed",
            package = self.package,
            used = framing.is_some()
        );
        framing.map(|f| f.of(&img))
    }

    fn preview(&self, img: &Image) -> io::Result<Temporary> {
        let jpeg = camera_image::preview(img, PREVIEW_SIDE)
            .map_err(|e| io::Error::other(format!("preview: errno {e}")))?;
        let dir = self.root.join("system").join(FRAMING_DIR);
        fs::create_dir_all(&dir)?;
        let name = crate::cacerts::hex(&crate::appcontainer::random_bytes(16)?);
        let file = Temporary(dir.join(format!("{name}.jpg")));
        fs::write(&file.0, jpeg)?;
        Ok(file)
    }

    /// The file picker for an image, then the part of it the user frames
    /// for `frame` (or cancel).
    pub(crate) fn choose_image(&self, frame: (u32, u32)) -> Choice {
        let picker = FilePickerDialog {
            mode: PickerMode::Open,
            mime_types: vec!["image/*".into()],
            patterns: PATTERNS.iter().map(|p| p.to_string()).collect(),
            multiple: false,
            suggested_name: String::new(),
            initial_dir: String::new(),
        };
        let body = DialogBody::FilePicker(picker);
        let outcome = match self.dialogs.request(&self.package, body, ASK_TIMEOUT) {
            Ok(o) => o,
            Err(e) => {
                warn!(
                    "camera_image_picker_failed",
                    package = self.package,
                    error = format!("{e:?}")
                );
                return Choice::Cancel;
            }
        };
        let picked = outcome.choice == choice::PICKED;
        let Some(path) = outcome.paths.first().filter(|_| picked) else {
            info!("camera_image_cancelled", package = self.package);
            return Choice::Cancel;
        };
        match read_image(Path::new(path), &self.root) {
            Ok(img) => {
                info!(
                    "camera_image_chosen",
                    package = self.package,
                    width = img.width,
                    height = img.height
                );
                self.framed(img, frame)
                    .map_or(Choice::Cancel, |i| Choice::Image(Arc::new(i)))
            }
            Err(r) => {
                warn!(
                    "camera_image_refused",
                    package = self.package,
                    reason = format!("{r:?}")
                );
                Choice::Cancel
            }
        }
    }
}

impl ImageSource for UserImages {
    fn offers_image(&self) -> bool {
        self.on()
    }

    fn ask(&self, camera: &str, frame: (u32, u32)) -> Choice {
        if !self.on() {
            return Choice::Camera;
        }
        let body = DialogBody::CameraSource(CameraSourceDialog {
            camera: camera.to_string(),
        });
        match self.dialogs.request(&self.package, body, ASK_TIMEOUT) {
            Ok(o) if o.choice == choice::CAMERA_USE => {
                info!("camera_source", package = self.package, source = "camera");
                Choice::Camera
            }
            Ok(o) if o.choice == choice::CAMERA_CHOOSE_IMAGE => self.choose_image(frame),
            Ok(_) => {
                info!("camera_source", package = self.package, source = "cancel");
                Choice::Cancel
            }
            Err(e) => {
                warn!(
                    "camera_source_not_asked",
                    package = self.package,
                    error = format!("{e:?}")
                );
                Choice::Cancel
            }
        }
    }

    fn pick(&self, frame: (u32, u32)) -> Choice {
        if !self.on() {
            return Choice::Cancel;
        }
        self.choose_image(frame)
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "andruna-camera-source-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A 24-bit BMP of `w` by `h` pixels, all of color (r, g, b).
    fn bmp(w: u32, h: u32, (r, g, b): (u8, u8, u8)) -> Vec<u8> {
        let row = (w * 3).div_ceil(4) * 4;
        let mut v = b"BM".to_vec();
        for x in [54 + row * h, 0, 54, 40, w, h] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&[1, 0, 24, 0]);
        for x in [0u32, row * h, 2835, 2835, 0, 0] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for _ in 0..h {
            let start = v.len();
            for _ in 0..w {
                v.extend_from_slice(&[b, g, r]);
            }
            v.resize(start + row as usize, 0);
        }
        v
    }

    #[test]
    fn the_setting_is_off_unless_it_says_yes() {
        assert!(!parse_image_in_place(""));
        assert!(!parse_image_in_place("image_in_place=no\n"));
        assert!(!parse_image_in_place("image_in_place=maybe\n"));
        assert!(parse_image_in_place("image_in_place=yes\n"));
        assert!(parse_image_in_place(
            "other=1\r\n image_in_place = yes \r\n"
        ));
        let d = temp("setting");
        assert!(!image_in_place(&d));
        fs::write(d.join(SETTINGS_FILE), "image_in_place=yes\n").unwrap();
        assert!(image_in_place(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn chosen_files_are_checked() {
        let d = temp("files");
        let root = d.join("Andruna");
        fs::create_dir_all(root.join("data").join("com.example.bank")).unwrap();
        let outside = d.join("cheque.bmp");
        fs::write(&outside, bmp(6, 4, (10, 200, 30))).unwrap();
        let img = read_image(&outside, &root).expect("an image outside Andruna's folder");
        assert_eq!((img.width, img.height), (6, 4));
        assert_eq!(img.pixel(0, 0), [30, 200, 10, 255]);
        // An app's own files.
        let inside = root.join("data").join("com.example.bank").join("x.bmp");
        fs::write(&inside, bmp(2, 2, (0, 0, 0))).unwrap();
        assert_eq!(read_image(&inside, &root), Err(Refused::AppData));
        // Not an image.
        let text = d.join("notes.jpg");
        fs::write(&text, "not an image").unwrap();
        assert_eq!(read_image(&text, &root), Err(Refused::NotAnImage));
        // Larger than 32 MiB (refused before it is read).
        let big = d.join("big.bmp");
        let f = fs::File::create(&big).unwrap();
        f.set_len(camera_image::MAX_FILE_BYTES + 1).unwrap();
        drop(f);
        assert_eq!(read_image(&big, &root), Err(Refused::TooLarge));
        assert_eq!(
            read_image(&d.join("missing.png"), &root),
            Err(Refused::Unreadable)
        );
        let _ = fs::remove_dir_all(&d);
    }

    const FRAME: (u32, u32) = (640, 480);

    /// Answers the next dialog as a manager (process 7) would.
    fn answer(d: &Dialogs, f: impl FnOnce(&Dialogs, crate::dialogs::Claimed)) {
        let (_, c) = d.wait(7, Duration::from_secs(10));
        f(d, c.expect("a dialog"));
    }

    #[test]
    fn the_user_is_asked_and_picks_an_image() {
        let d = temp("ask");
        let root = d.join("Andruna");
        fs::create_dir_all(root.join("system")).unwrap();
        let file = d.join("doc.bmp");
        fs::write(&file, bmp(8, 8, (255, 255, 255))).unwrap();
        let dialogs = Arc::new(Dialogs::new(Box::new(|_| true)));
        let images = Arc::new(UserImages::new(
            "com.example.bank".into(),
            root.clone(),
            dialogs.clone(),
        ));

        // Off: no image camera, no question.
        assert!(!images.offers_image());
        assert!(matches!(
            images.ask("Integrated Camera", FRAME),
            Choice::Camera
        ));
        assert!(matches!(images.pick(FRAME), Choice::Cancel));
        assert!(dialogs.is_empty());

        fs::write(
            root.join("system").join(SETTINGS_FILE),
            "image_in_place=yes\n",
        )
        .unwrap();
        assert!(images.offers_image());

        // "Use the camera".
        let i2 = images.clone();
        let t = thread::spawn(move || i2.ask("Integrated Camera", FRAME));
        answer(&dialogs, |d, c| {
            assert_eq!(c.package, "com.example.bank");
            assert_eq!(
                c.body,
                DialogBody::CameraSource(CameraSourceDialog {
                    camera: "Integrated Camera".into(),
                })
            );
            d.finish(7, c.id, choice::CAMERA_USE).unwrap();
        });
        assert!(matches!(t.join().unwrap(), Choice::Camera));

        // "Cancel".
        let i2 = images.clone();
        let t = thread::spawn(move || i2.ask("Integrated Camera", FRAME));
        answer(&dialogs, |d, c| {
            d.finish(7, c.id, choice::DISMISSED).unwrap();
        });
        assert!(matches!(t.join().unwrap(), Choice::Cancel));

        // "Choose an image", then the picker.
        let i2 = images.clone();
        let t = thread::spawn(move || i2.ask("Integrated Camera", FRAME));
        answer(&dialogs, |d, c| {
            d.finish(7, c.id, choice::CAMERA_CHOOSE_IMAGE).unwrap();
        });
        answer(&dialogs, |d, c| {
            let DialogBody::FilePicker(p) = &c.body else {
                panic!("a picker: {:?}", c.body);
            };
            assert_eq!(p.mode, PickerMode::Open);
            assert!(!p.multiple);
            assert!(p.patterns.iter().any(|x| x == "*.jpg"));
            d.finish_picked(7, c.id, vec![file.display().to_string()])
                .unwrap();
        });
        // Then the framing, of an image of its own.
        let mut shown = PathBuf::new();
        answer(&dialogs, |d, c| {
            let DialogBody::FrameImage(f) = &c.body else {
                panic!("a framing: {:?}", c.body);
            };
            assert_eq!((f.width, f.height), FRAME);
            shown = PathBuf::from(&f.path);
            let seen = camera_image::decode(&fs::read(&shown).unwrap()).unwrap();
            assert_eq!((seen.width, seen.height), (8, 8));
            assert!(d.finish_picked(7, c.id, vec![]).is_err());
            d.finish_picked(7, c.id, vec!["0 0 0 65536 32768".into()])
                .unwrap();
        });
        let Choice::Image(img) = t.join().unwrap() else {
            panic!("an image");
        };
        assert_eq!((img.width, img.height), (8, 4));
        assert!(!shown.exists(), "the framing's image stays");

        // Closing the framing is a cancel, and so is what is no framing.
        for text in [None, Some("0 0 0 0 0")] {
            let i2 = images.clone();
            let t = thread::spawn(move || i2.pick(FRAME));
            answer(&dialogs, |d, c| {
                d.finish_picked(7, c.id, vec![file.display().to_string()])
                    .unwrap();
            });
            answer(&dialogs, |d, c| match text {
                None => {
                    d.finish(7, c.id, choice::DISMISSED).unwrap();
                }
                Some(text) => {
                    d.finish_picked(7, c.id, vec![text.into()]).unwrap();
                }
            });
            assert!(matches!(t.join().unwrap(), Choice::Cancel));
        }

        // The image camera: the picker at once; closing it cancels.
        let i2 = images.clone();
        let t = thread::spawn(move || i2.pick(FRAME));
        answer(&dialogs, |d, c| {
            assert!(matches!(c.body, DialogBody::FilePicker(_)));
            d.finish(7, c.id, choice::DISMISSED).unwrap();
        });
        assert!(matches!(t.join().unwrap(), Choice::Cancel));
        let _ = fs::remove_dir_all(&d);
    }
}
