# 0252 - Framing the image chosen in place of a camera

**Status:** accepted by the maintainer, 2026-12-22.

## Context
With the setting of [ADR 0175](0175-an-image-chosen-in-place-of-a-camera.md)
on, an image the user chooses is shown to the app whole, centred on black.
A person with a phone would move closer: an app that photographs a cheque
wants it to fill the camera's view, and a scan of a whole page, or a
photo taken sideways, shows it too small or turned.

## Decision
After the user chooses an image, the manager shows it in a frame of the
shape of what the app gets. The user zooms (slider, wheel, pinch, plus and
minus), moves it (drag, arrow keys) and turns it by quarters, then "Use
this picture" or "Cancel".

- **When.** After every choice of an image: at the first start of a camera
  stream, at a further picture (ADR 0175, amendment of 2026-12-18), and in
  the camera window (ADR 0240), where the frame has the image's own shape.
  It opens with the whole image, so one click gives what ADR 0175 gave.
- **What crosses.** sysd decodes the file as before and writes a JPEG of at
  most 2048 pixels a side to `system\framing` for the window (dialog type
  14). The manager answers with quarters and a rectangle in 1/65536 of the
  turned image, never with pixels. sysd checks it, turns and cuts the image
  it decoded, at its full resolution, and deletes the JPEG. A folder left
  by a sysd that ended is removed at the next start.
- **Cancel**, a closed window and an answer that is not a part of the image
  are the Cancel of ADR 0175. If the JPEG cannot be made, the app gets the
  whole image, as before this ADR.
- **The app** learns nothing of it. It gets frames, as in ADR 0175.

## Consequences
- The zoom is from the whole image up to 10 times. There is no free
  rotation and no correction of perspective.
- The frame is the camera's. An app that shows only a part of its preview
  cuts more off, and the window cannot know that.
- Choosing an image takes one more click.
- Tests: the cut and the parser (andruna-media), the dialog, Cancel and a
  bad answer (`camera_source.rs`, `pictures.rs`), the framing's arithmetic
  (manager tests), and the camera guest tests answer the window through
  sysd's dialog queue.
