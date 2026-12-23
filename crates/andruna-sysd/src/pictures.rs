//! Pictures for apps that ask the camera app for one (ADR 0240):
//! `MediaStore.ACTION_IMAGE_CAPTURE`.
//!
//! The system server asks for a picture (`TakePicture`). The manager's
//! camera window takes it and writes a JPEG into a folder made for this
//! one question, `system\captures\<random>`. sysd opens that file, takes it
//! off the disk and hands the open file to the system server, which gives
//! the app the picture. The app learns nothing else: not the camera, not a
//! path. With "an image in place of a camera" on (ADR 0175) the window also
//! offers "Choose an image", which sysd reads itself and turns into a JPEG.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use andruna_ipc::broker::ErrorCode;
use andruna_ipc::{DialogBody, TakePictureDialog, choice};
use andruna_media::camera_remote::Choice;
use andruna_media::{camera, camera_image};

use crate::camera_source::{UserImages, image_in_place};
use crate::dialogs::{Dialogs, RequestError};
use crate::info;

/// How long the camera window waits for the user.
const TAKE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How often sysd looks whether the app still runs.
const APP_CHECK: Duration = Duration::from_secs(2);
/// The largest picture taken from the manager.
pub const MAX_BYTES: u64 = 128 * 1024 * 1024;
/// The quality of a JPEG made from an image the user chose.
const QUALITY: u32 = 92;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Why there is no answer from the user.
#[derive(Debug)]
pub enum PictureError {
    /// No manager could show the window.
    NoHost,
    /// The app has a camera window open already.
    Busy,
    /// The app or sysd ended, or the user did not answer.
    Ended,
    /// What the manager named is not a picture it took.
    Refused(&'static str),
    Io(io::Error),
}

impl PictureError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::NoHost => ErrorCode::NoDialogHost,
            Self::Refused(_) => ErrorCode::Invalid,
            Self::Busy | Self::Ended | Self::Io(_) => ErrorCode::Io,
        }
    }
}

impl fmt::Display for PictureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHost => f.write_str("no manager to show the camera window"),
            Self::Busy => f.write_str("the app's camera window is open already"),
            Self::Ended => f.write_str("the camera window ended without an answer"),
            Self::Refused(why) => write!(f, "not a picture: {why}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for PictureError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The camera window for the apps.
pub struct Pictures {
    /// `%LOCALAPPDATA%\Andruna`.
    root: PathBuf,
    dialogs: Arc<Dialogs>,
    /// Whether a package still runs.
    running: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// The packages with a window open.
    open: Mutex<HashSet<String>>,
    cleaned: Once,
}

/// The folder of one question and the package it is for; both end with it.
struct Question<'a> {
    pictures: &'a Pictures,
    package: &'a str,
    folder: PathBuf,
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
        self.pictures.lock().remove(self.package);
    }
}

impl Pictures {
    pub fn new(
        root: PathBuf,
        dialogs: Arc<Dialogs>,
        running: Box<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            root,
            dialogs,
            running,
            open: Mutex::default(),
            cleaned: Once::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks the user for a picture for `package`: a JPEG and its size, or
    /// `None` when the window was closed.
    pub fn take(&self, package: &str) -> Result<Option<(File, u64)>, PictureError> {
        let question = self.question(package)?;
        let image = image_in_place(&self.root.join("system"));
        let body = DialogBody::TakePicture(TakePictureDialog {
            folder: question.folder.display().to_string(),
            image,
        });
        let outcome = self
            .dialogs
            .request_while(package, body, TAKE_TIMEOUT, APP_CHECK, || {
                (self.running)(package)
            })
            .map_err(|e| match e {
                RequestError::NoHost => PictureError::NoHost,
                RequestError::TimedOut | RequestError::Stopped | RequestError::Withdrawn => {
                    PictureError::Ended
                }
            })?;
        // A picture comes with its path, "Choose an image" without one.
        let taken = match (outcome.paths.first(), outcome.choice) {
            (Some(path), choice::PICTURE_TAKEN) => {
                Some(open_taken(&question.folder, Path::new(path))?)
            }
            (None, choice::PICTURE_CHOOSE_IMAGE) if image => {
                self.chosen(package, &question.folder)?
            }
            _ => None,
        };
        info!(
            "picture_for_app",
            package = package,
            bytes = taken.as_ref().map_or(0, |t| t.1)
        );
        Ok(taken)
    }

    fn question<'a>(&'a self, package: &'a str) -> Result<Question<'a>, PictureError> {
        if !self.lock().insert(package.to_string()) {
            return Err(PictureError::Busy);
        }
        let all = self.root.join("system").join("captures");
        // What an earlier sysd left when it ended with a window open.
        self.cleaned.call_once(|| {
            let _ = fs::remove_dir_all(&all);
        });
        let mut question = Question {
            pictures: self,
            package,
            folder: PathBuf::new(),
        };
        let name: String = crate::appcontainer::random_bytes(16)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        question.folder = all.join(name);
        fs::create_dir_all(&question.folder)?;
        Ok(question)
    }

    /// The image the user chooses in place of a camera, as a JPEG.
    fn chosen(&self, package: &str, folder: &Path) -> Result<Option<(File, u64)>, PictureError> {
        let images = UserImages::new(package.into(), self.root.clone(), self.dialogs.clone());
        let Choice::Image(img) = images.choose_image((0, 0)) else {
            return Ok(None);
        };
        let failed = |_| PictureError::Refused("the image could not be written as a JPEG");
        // The encoder takes even sizes.
        let even = |n: u32| (n & !1).max(2);
        let (w, h) = (even(img.width), even(img.height));
        let nv12 = camera_image::letterbox_nv12(&img, w, h);
        let jpeg = camera::jpeg(&nv12, w, h, QUALITY).map_err(failed)?;
        let path = folder.join("image.jpg");
        fs::write(&path, jpeg)?;
        open_taken(folder, &path).map(Some)
    }
}

/// Opens the picture `path` in `folder` and takes it off the disk: the open
/// file is all that is left of it.
fn open_taken(folder: &Path, path: &Path) -> Result<(File, u64), PictureError> {
    if path.parent() != Some(folder) || path.file_name().is_none() {
        return Err(PictureError::Refused("outside of its folder"));
    }
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(PictureError::Refused("not a file"));
    }
    if meta.len() > MAX_BYTES {
        return Err(PictureError::Refused("too large"));
    }
    let mut start = [0; 3];
    if f.read_exact(&mut start).is_err() || start != [0xFF, 0xD8, 0xFF] {
        return Err(PictureError::Refused("not a JPEG"));
    }
    f.seek(SeekFrom::Start(0))?;
    fs::remove_file(path)?;
    Ok((f, meta.len()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::*;

    const APP: &str = "com.example.chat";
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];

    struct Rig {
        root: PathBuf,
        dialogs: Arc<Dialogs>,
        pictures: Arc<Pictures>,
        running: Arc<AtomicBool>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("andruna-pictures-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("system")).unwrap();
            let dialogs = Arc::new(Dialogs::default());
            let running = Arc::new(AtomicBool::new(true));
            let r = running.clone();
            Self {
                pictures: Arc::new(Pictures::new(
                    root.clone(),
                    dialogs.clone(),
                    Box::new(move |_| r.load(Ordering::SeqCst)),
                )),
                root,
                dialogs,
                running,
            }
        }

        /// The next dialog, claimed as the manager would.
        fn dialog(&self) -> (u64, DialogBody) {
            let (_, c) = self
                .dialogs
                .wait(std::process::id(), Duration::from_secs(20));
            let c = c.expect("a dialog");
            assert_eq!(c.package, APP);
            (c.id, c.body)
        }

        fn window(&self) -> (u64, TakePictureDialog) {
            let (id, DialogBody::TakePicture(d)) = self.dialog() else {
                panic!("not the camera window");
            };
            (id, d)
        }

        fn take(&self) -> thread::JoinHandle<Result<Option<(File, u64)>, PictureError>> {
            let p = self.pictures.clone();
            thread::spawn(move || p.take(APP))
        }

        fn left(&self) -> usize {
            fs::read_dir(self.root.join("system").join("captures")).map_or(0, |d| d.count())
        }
    }

    fn me() -> u32 {
        std::process::id()
    }

    #[test]
    fn a_picture_is_handed_over_and_leaves_the_disk() {
        let r = Rig::new("taken");
        // An earlier sysd's leftover.
        fs::create_dir_all(r.root.join("system").join("captures").join("old")).unwrap();
        for _ in 0..2 {
            let t = r.take();
            let (id, d) = r.window();
            assert!(!d.image);
            let path = Path::new(&d.folder).join("picture.jpg");
            fs::write(&path, JPEG).unwrap();
            // The choice of an image is not offered, and no picture comes
            // without a path.
            for c in [choice::PICTURE_CHOOSE_IMAGE, choice::PICTURE_TAKEN] {
                assert!(r.dialogs.finish(me(), id, c).is_err());
            }
            r.dialogs
                .finish_picked(me(), id, vec![path.display().to_string()])
                .unwrap();
            let (mut f, size) = t.join().unwrap().unwrap().unwrap();
            assert_eq!(size, JPEG.len() as u64);
            assert!(!path.exists());
            assert_eq!(r.left(), 0);
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            assert_eq!(got, JPEG);
        }
    }

    #[test]
    fn a_closed_window_gives_no_picture() {
        let r = Rig::new("closed");
        let t = r.take();
        let (id, _) = r.window();
        // One window at a time for an app.
        assert!(matches!(r.pictures.take(APP), Err(PictureError::Busy)));
        r.dialogs.finish(me(), id, choice::DISMISSED).unwrap();
        assert!(t.join().unwrap().unwrap().is_none());
        assert_eq!(r.left(), 0);
        // And the next one opens.
        let t = r.take();
        let (id, _) = r.window();
        r.dialogs.finish(me(), id, choice::DISMISSED).unwrap();
        assert!(t.join().unwrap().unwrap().is_none());
    }

    #[test]
    fn the_window_ends_with_the_app() {
        let r = Rig::new("ended");
        let t = r.take();
        r.window();
        r.running.store(false, Ordering::SeqCst);
        assert!(matches!(t.join().unwrap(), Err(PictureError::Ended)));
        assert_eq!(r.left(), 0);
    }

    #[test]
    fn only_a_picture_in_the_folder_is_taken() {
        let r = Rig::new("refused");
        let outside = r.root.join("private.jpg");
        fs::write(&outside, JPEG).unwrap();
        for case in 0..4 {
            let t = r.take();
            let (id, d) = r.window();
            let folder = Path::new(&d.folder);
            let path = match case {
                0 => outside.clone(),
                1 => folder.join("..").join("..").join("..").join("private.jpg"),
                2 => {
                    fs::write(folder.join("text.jpg"), "text").unwrap();
                    folder.join("text.jpg")
                }
                _ => folder.join("missing.jpg"),
            };
            r.dialogs
                .finish_picked(me(), id, vec![path.display().to_string()])
                .unwrap();
            assert!(t.join().unwrap().is_err(), "case {case}");
            assert_eq!(r.left(), 0);
        }
        assert!(outside.exists());
    }

    #[test]
    fn an_image_the_user_chose_becomes_a_jpeg() {
        let r = Rig::new("image");
        fs::write(
            r.root
                .join("system")
                .join(crate::camera_source::SETTINGS_FILE),
            "image_in_place=yes\n",
        )
        .unwrap();
        // A 3 x 5 picture, larger than Andruna's data folder may hold: it
        // lies outside of it.
        let bmp = std::env::temp_dir().join(format!("andruna-pictures-{}.bmp", me()));
        let (w, h) = (3u32, 5u32);
        let row = (w * 3).div_ceil(4) * 4;
        let mut b = b"BM".to_vec();
        for v in [
            54 + row * h,
            0,
            54,
            40,
            w,
            h,
            1 | 24 << 16,
            0,
            row * h,
            0,
            0,
            0,
            0,
        ] {
            b.extend(v.to_le_bytes());
        }
        b.resize((54 + row * h) as usize, 200);
        fs::write(&bmp, b).unwrap();
        let t = r.take();
        let (id, d) = r.window();
        assert!(d.image);
        r.dialogs
            .finish(me(), id, choice::PICTURE_CHOOSE_IMAGE)
            .unwrap();
        let (id, DialogBody::FilePicker(_)) = r.dialog() else {
            panic!("not the picker");
        };
        r.dialogs
            .finish_picked(me(), id, vec![bmp.display().to_string()])
            .unwrap();
        // The framing (ADR 0252), of any shape.
        let (id, DialogBody::FrameImage(d)) = r.dialog() else {
            panic!("not the framing window");
        };
        assert_eq!((d.width, d.height), (0, 0));
        r.dialogs
            .finish_picked(me(), id, vec!["0 0 0 65536 65536".into()])
            .unwrap();
        let (mut f, _) = t.join().unwrap().unwrap().unwrap();
        fs::remove_file(&bmp).unwrap();
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        let img = camera_image::decode(&got).unwrap();
        assert_eq!((img.width, img.height), (2, 4));
        assert!(
            img.pixel(1, 1)[0].abs_diff(200) < 12,
            "{:?}",
            img.pixel(1, 1)
        );
        assert_eq!(r.left(), 0);
    }
}
