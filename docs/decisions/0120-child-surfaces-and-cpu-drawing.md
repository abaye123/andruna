# 0120 - Child surfaces, opaque backings and CPU drawing into windows

**Status:** proposed, 2026-12-02

## Context
A window draws into its compositor surface (ADR 0085); dialogs and popups
get surfaces of their own (ADR 0108). Apps also make layers of their own:
a `SurfaceView` (and `GLSurfaceView`, `VideoView`, camera previews, game
engines) builds a container layer under its window's bounds layer and a
buffer layer under that, places it with transactions (position, matrix,
crop, relative z order, show and hide; with hardware acceleration from the
render thread, merged into the window's next frame) and renders into the
buffer layer's `Surface` with EGL or `lockCanvas`. A z-below `SurfaceView`
(the default) sits under its window, which HWUI punches a transparent hole
into. Until now every child control had no compositor surface (its
`Surface` was invalid), transactions were dropped, and `lockCanvas`
threw, so a `SurfaceView` showed nothing and a window without hardware
acceleration drew nothing. The window's surface ignored alpha, as an opaque
SurfaceFlinger layer does, so a hole would have shown nothing either.

## Decision
- **Child surfaces.** The window channel gets `CreateChild` (parent, buffer
  size, opaque), its answer `ChildCreated`, `ChildGeometry` (position in
  the parent's pixels, scale, order among the parent's children with
  negative below the parent, visibility, alpha, crop in buffer pixels,
  buffer size) and `RemoveChild`. The compositor accepts a parent only
  among the window's own surfaces that are not children themselves,
  attaches the new surface (hidden until placed) and moves children with
  their parent; removing a surface removes its children. andruna-app
  offers them to guest code as host functions (`__andruna_child_surface`,
  `__andruna_child_place`, `__andruna_child_remove`).
- **The layer tree in the app.** Andruna's view natives keep every control
  of the process as a layer by handle: the window service's controls are
  roots, a buffer layer created under a root gets a child surface at
  creation (its layer id is the surface id, so its `BLASTBufferQueue`'s
  `Surface` is that surface's `ANativeWindow`). The transaction setters of
  position, layer, relative layer, flags (hidden, opaque), alpha, matrix
  (its scale), window crop and crop, and reparent are recorded per
  transaction and applied when the transaction is applied, by whoever: a
  `SurfaceView`'s position is merged into the window's next frame on
  HWUI's render thread, which applies it through libgui directly, so
  libgui calls hooks the natives set when a transaction is applied, merged
  or cleared (`patches/frameworks/native/0006`). A transaction merged into
  a frame applies at once (the window's frames go through its swap chain,
  not transactions). After each
  change the natives compute each child surface's geometry down the tree
  as SurfaceFlinger does (positions and scales composed, crops
  intersected, hidden or zero alpha anywhere hides it, a detached layer is
  hidden; z order by z paths from the root following relative layers,
  negative z below the parent) and send what changed. A layer goes when no
  control and no other layer refers to it; a child surface with it.
- **The window service keeps a window's `SurfaceControl`** while its
  surface stays, resizing it, instead of a new one per relayout, so layers
  parented to the window keep their parent (as WindowManagerService's
  window surface does).
- **Alpha of opaque windows.** Every app surface's producer presents
  premultiplied alpha (`Attach.translucent` is always set). An opaque
  surface (a window whose format has no alpha, an opaque `SurfaceView`)
  gets an opaque black backing visual covering its buffer, stacked below
  the surface and its below-children. Premultiplied content over black
  shows exactly what ignoring alpha shows, so an opaque window looks as
  before, and a child surface stacked between the backing and the window
  shows through the window's transparent pixels, as through
  SurfaceFlinger's hole. The backing is an 8x8 black composition surface
  stretched by its visual's transform (no memory per size).
- **CPU drawing.** andruna-gles gives a window a CPU buffer
  (`andruna_window_lock`, `andruna_window_unlock_and_post`, resolved
  through `__andruna_gles_resolve`): RGBA in system memory, kept between
  frames (the pixels outside the dirty rectangle stay, as Android copies
  them back), posted by copying it bottom row first into a flip-model
  composition swap chain on its own Direct3D 11 device for the window's
  surface handle and presenting it. `Surface.lockCanvas` hands the buffer
  to the Java canvas with libhwui's `ACanvas_setBuffer`;
  `unlockCanvasAndPost` posts it. A window drawn through EGL cannot be
  locked (one swap chain per surface), as Android refuses a CPU connection
  to a queue EGL holds.
  The CPU's buffer and swap chain go with the window's buffer queue
  (`andruna_window_disconnect_cpu`), so that the next activity's renderer
  can have the task window's surface.

- **GL from Java.** The framework's natives of `android.opengl` (EGL14,
  EGL15, EGLExt, GLES10 to GLES32) and `com.google.android.gles_jni`
  (`EGLImpl`, `GLImpl`, which `GLSurfaceView` uses) are built from their
  AOSP sources into `libandruna_view.so` (hwui stage, which has libgui and
  andruna-gles' guest EGL and GLES libraries; on Android they are in
  libandroid_runtime) and registered with the view natives. What they take
  from libandroid_runtime is defined beside them (`opengl_register.cpp`);
  the OpenGL ES 1 extension names and Android's `*Bounds` pointer
  functions the guest libraries lack forward to the core functions
  (`opengl_es1.cpp`).

- **TextureView (amendment, 2026-12-02).** The natives of
  `android.graphics.SurfaceTexture` and `android.view.TextureView` (their
  AOSP sources) are built into `libandruna_view.so` beside the OpenGL ones.
  `Surface(SurfaceTexture)` is a libgui `Surface` on the SurfaceTexture's
  buffer queue in the app process: EGL renders into it as into any queue
  surface (ADR 0072), `lockCanvas` locks its gralloc buffers through the
  queue (andruna-gles answers `-ENODEV` for a window that is not one of its
  own), and HWUI's texture layer imports each frame as an EGL image. No
  compositor surface is involved: the frame is part of the window's.
  A producer may draw once and destroy its surface (2026-12-11): the
  SurfaceTexture then forgets the buffer, and the layer keeps the frame it
  took, at the view's size (`patches/frameworks/base/0010`,
  `patches/frameworks/native/0007`, tests/texture_frames.rs in
  andruna-sysd).
- **Transaction callbacks (amendment, 2026-12-02).** Commit listeners
  (`addTransactionCommittedListener`) and window infos listeners of a
  transaction are called, on a thread of their own, when it is applied.

## Consequences
- The window service keeps one `SurfaceControl` per window surface, so
  ViewRootImpl no longer recreates its `BLASTBufferQueue` at every relayout.
- `SurfaceView`, `GLSurfaceView` and `lockCanvas` drawing show in their
  view's rectangle, below or above the window as the app asks, clipped by
  the window's bounds layer and the view's clip; windows with hardware
  acceleration off draw.
- Every opaque surface costs one more (tiny) visual and DirectComposition
  blends the surface over it instead of copying it.
- Not shown: rotation and skew of a layer's matrix, color layers (a
  `SurfaceView`'s background), corner radius, blur, a layer's alpha below
  1 on an opaque surface blends its backing too (darker than on Android);
  layers outside a window's tree (an app's own root `SurfaceControl`s);
  `SurfaceControlViewHost` packages from other processes.
- The window channel's messages change; both sides ship together.
