# 0175 - An image chosen by the user in place of a camera

**Status:** accepted by the maintainer, 2026-12-06. Amended 2026-12-10:
the question comes when an app starts a camera, not when it opens one.
Amended 2026-12-18 (approved by the maintainer): a picture after the
first asks for the image again.

## Context
A PC often has no camera, and when it has one it faces the user and its
picture is poor. Apps that photograph a document (a cheque deposit, an ID
scan, a receipt) cannot work: they need a sharp, flat picture of paper,
and many offer no way to choose a file instead. The PC's cameras reach
apps through sysd (ADR 0151, ADR 0156): sysd produces every frame the
legacy API, Camera2 and CameraX receive. Rules 1 to 3 of the compatibility
policy forbid replacing the operation or inventing a camera, so offering a
file as a camera needs the maintainer's decision.

## Decision
The maintainer decided on 2026-12-06 that the user may choose an image file
from the PC in place of a camera, as a setting that is off by default. It
is the one decided exception to rules 1 to 3 (the compatibility policy,
"An image chosen by the user in place of a camera").

- **The setting.** The management app's Settings page, Camera section:
  "Allow choosing an image from the PC instead of taking a photo". Off by
  default. sysd stores it in its data folder and reads it at every camera
  use, so a change applies to the next camera use: the next open or first
  start, and the
  camera list of an app process started after the change (a process lists
  the cameras once, as on Android). While it is off nothing changes:
  cameras are exactly the PC's.
- **One more camera while it is on.** The camera list gains "Andruna
  image": its id comes after the PC's cameras, it faces back, has fixed
  focus and no flash. It exists on a PC with no camera at all, so
  `android.hardware.camera` and `android.hardware.camera.any` are declared
  while the setting is on (the system server reads the features when it
  starts, ADR 0138). Its sizes are 2592x1944, 1920x1080, 1280x960,
  1280x720 and 640x480, at up to 30 frames a second; its other
  characteristics are those of a LEGACY camera as ADR 0156 lists them.
- **The question.** It comes when an app wants frames: at the first start
  of a camera it opened (the first preview, picture or capture request).
  For "Andruna image" that is Windows' file picker; for a PC camera,
  "<App> wants to use the camera." with "Use the camera", "Choose an
  image" and "Cancel". An open shows nothing and opens no device, because
  on Android it shows nothing either and apps open every camera at start
  only to read its parameters; it answers with the size asked for and the
  rate the camera has for it. The device or the image is opened at that
  first start; if the device gives another size than the one answered, the
  start fails and no frame is sent. The `CAMERA` permission is still
  required and asked for as today (ADR 0151), at the open.
- **How long an answer holds.** Until the app closes the camera, and for 5
  seconds after: a new size, a picture or a restarted preview keep it.
  Cancel, in the question or in the picker, fails the start with Android's
  own errors: the legacy API's `startPreview failed` (a
  `RuntimeException`), Camera2's `StateCallback.onDisconnected`, which
  CameraX handles as a camera in use. It holds for 5 seconds for every
  camera of that app process, so an app that falls back to its next camera
  does not ask again at once, and every attempt refused in that time
  renews it: CameraX opens a lost camera again every second or so, and
  would otherwise bring the question back every 5 seconds. While it holds,
  a camera whose start it refused does not open either (the legacy API's
  "Fail to connect to camera service", Camera2's `CameraAccessException`):
  after an open that succeeds, CameraX starts its retries anew. A start
  after that time asks again.
- **Who asks.** The question and the picker are system dialogs shown by
  the management app for sysd (ADR 0070), never by the app's process. The
  app never gets the file or its path, only frames.
- **The image source, in sysd's camera broker.** A capture is either a
  Media Foundation device or a decoded image. Windows Imaging Component
  decodes the file (JPEG, PNG, BMP, GIF, WebP, and HEIC when its codec is
  installed) and applies its EXIF orientation. sysd scales it into the
  configured size with its shape kept, centred on black, converts it to
  NV12 and sends it as a steady stream at the stream's rate, so preview,
  analysis (ImageAnalysis, barcode or edge detection) and capture all see
  it. A picture (`takePicture`, a Camera2 JPEG still) is encoded from that
  frame at the requested size by WIC, as for a PC camera. A file larger
  than 32 MiB, a file WIC does not decode as an image, and a file inside
  Andruna's own data folders (the apps' data) are refused; the start then
  fails as for Cancel.
- **Why sysd.** Frames are already produced there for every API, so the
  legacy API, Camera2 and CameraX get the image with no change in the app
  process, and the file is read outside the app's AppContainer.

- **A fresh picture (amendment, 2026-12-18).** A picture is not a new
  picture when it shows the same image: a document app that photographs
  a card's front and back keeps the camera open between them. The legacy
  API's `takePicture` tells sysd a picture comes
  (`andruna_camera_picture`, the control message `PICTURE`). The first
  picture of an answer is its image, as the preview showed it; each
  further one asks again (the picker for "Andruna image", the question
  for a PC camera), and the preview then shows the new answer. A Cancel
  there keeps the previous image: the picture does not fail, as a failed
  `takePicture` is an exception many apps do not catch. Camera2 and
  CameraX still captures do not tell it yet (quality debt).

## Honesty limits
- The app is told the frames come from a camera named "Andruna image" (or
  from the PC camera it opened). It is not told they come from a file.
  This is the exception to rules 1 to 3, and the setting is off until the
  user turns it on.
- Apps that check liveness (a moving face, several frames that differ) or
  that rely on Play Integrity still refuse. The setting's text says so.

## Consequences
- Apps that photograph documents work on a PC without a camera, or with a
  camera that cannot take a sharp picture of paper, when the user turns
  the setting on and chooses a scan or a photo.
- An app that opens cameras only to read their parameters is never
  interrupted. A camera open can wait for the permission dialog, and the
  first start for the question and the picker; a stop or a close the app
  asks for meanwhile waits too, and then wins over the answer.
- With the setting on, what opening a device can refuse (another program
  holds it, Windows' privacy setting) reaches the app at the start, as a
  failed preview or a disconnected camera, not at the open.
- sysd logs each open, start (or failed start) and close of a camera with
  the package and the camera's name (`camera_opened`, `camera_started`,
  `camera_not_started`, `camera_closed`), so a report shows whether an app
  only opened the cameras.
- `ACTION_IMAGE_CAPTURE` with no camera app to handle it is out of scope
  here.
- Tests: sysd unit tests for the image source (EXIF orientations, the
  letterbox, NV12 against a known image, the size cap, a non-image) and
  for the answer kept until close and Cancel; the camera list and the
  features with the setting on and off and with no PC camera;
  `crates/andruna-sysd/tests/camera_image_channel.rs` for opens that ask
  nothing, the question at the first start, Cancel and its hold, and the
  promised size; the guest tests `crates/andruna-sysd/tests/camera2_app.rs`
  and `camera_app.rs` open and close every camera, then answer the
  question and the picker through sysd's dialog queue, as the permission
  dialog is answered. They use synthetic cameras unless
  `ANDRUNA_TEST_PC_CAMERA=1` is set.
