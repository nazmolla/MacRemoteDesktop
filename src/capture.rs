//! Screen capture for the RDP display layer.
//!
//! macOS uses ScreenCaptureKit via the `screencapturekit` crate. Other targets
//! get a static-rectangle stub so the protocol layer still builds and can be
//! exercised on Linux CI.

use crate::sync_ext::LockExt;
use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::Result;
use bytes::Bytes;
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayUpdate, PixelFormat, RdpServerDisplay,
    RdpServerDisplayUpdates,
};
use tokio::sync::Notify;

use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use crate::cursor::CursorState;

/// Tuning for the H.264 on-demand-keyframe feature (`--keyframe-on-change`).
/// Built from CLI flags in `main.rs`; all percentages are of the full frame.
#[derive(Clone, Copy, Debug)]
pub struct KeyframeOnChange {
    /// Master switch (`--keyframe-on-change` / `--no-keyframe-on-change`).
    pub enabled: bool,
    /// Dirty-area threshold at or above which an immediate keyframe is forced.
    /// A change this large (window raised to front, scroll, app launch) renders
    /// as a big P-frame that some clients resolve cleanly only on the next
    /// periodic IDR; an on-demand IDR lands it at once. Typing/caret changes are
    /// a few percent and stay below this. Fired only on the rising edge (see
    /// `kf_armed`), so this is "a large change *began*", not "is ongoing".
    pub change_pct: u64,
    /// Lowered threshold used briefly after a mouse click. A click often drives a
    /// moderate change (dropdown, dialog, button repaint) below the normal bar;
    /// the IDR still only fires if a real change follows, so no-op clicks cost
    /// nothing.
    pub click_pct: u64,
    /// How long after a click the lowered `click_pct` threshold applies.
    pub click_window: Duration,
}

/// Shared click→keyframe hint. `input.rs` records a mouse-down timestamp; the
/// H.264 capture path lowers its keyframe dirty-area threshold for a short
/// window afterward (see [`KEYFRAME_CHANGE_PCT_POST_CLICK`]). Cheap to clone
/// (one `Arc`); the timestamp is a relaxed atomic since exact ordering doesn't
/// matter for a heuristic.
#[derive(Clone)]
pub struct ClickSignal {
    inner: Arc<ClickInner>,
}

struct ClickInner {
    epoch: Instant,
    /// Milliseconds since `epoch` of the last click; 0 means "never clicked".
    last_click_ms: AtomicU64,
}

impl ClickSignal {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ClickInner {
                epoch: Instant::now(),
                last_click_ms: AtomicU64::new(0),
            }),
        }
    }

    /// Record a click "now". Called from the input handler on mouse-button down.
    pub fn record_click(&self) {
        let ms = self.inner.epoch.elapsed().as_millis() as u64;
        // max(1) so a click at t≈0 isn't mistaken for "never".
        self.inner.last_click_ms.store(ms.max(1), Ordering::Relaxed);
    }

    /// True if the last click was within `window` of now.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn within(&self, window: Duration) -> bool {
        let last = self.inner.last_click_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = self.inner.epoch.elapsed().as_millis() as u64;
        now.saturating_sub(last) <= window.as_millis() as u64
    }
}

impl Default for ClickSignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Clamp a display dimension into the u16 range RDP sizes use.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn saturate_u16(v: u32) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

fn pack_size(width: u16, height: u16) -> u32 {
    (u32::from(width) << 16) | u32::from(height)
}

fn unpack_size(packed: u32) -> (u16, u16) {
    ((packed >> 16) as u16, (packed & 0xFFFF) as u16)
}

/// Debounce window for a client-driven live resize (MS-RDPEDISP monitor-layout
/// PDU, sent by the client when its window is resized mid-session). A drag can
/// emit several layout PDUs a second; applying one is a full RDP core
/// deactivation-reactivation (fresh SCK stream, resized framebuffer), so we
/// wait for the drag to settle rather than resizing on every tick.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(400);

/// A client-driven live-resize request (MS-RDPEDISP), debounced.
/// `CaptureDisplay::request_layout` calls [`PendingResize::request`] on every
/// monitor-layout PDU the client sends; the capture loop calls
/// [`PendingResize::take_settled`] each iteration and only acts once
/// [`RESIZE_DEBOUNCE`] has passed since the *last* PDU, so a multi-tick drag
/// produces one resize, not one per tick. Same epoch+millis pattern as
/// [`ClickSignal`] — one `Arc`, lock-free.
#[derive(Clone)]
pub struct PendingResize {
    inner: Arc<PendingResizeInner>,
}

struct PendingResizeInner {
    epoch: Instant,
    /// Packed size of the most recently requested resize. Meaningless while
    /// `last_update_ms == 0`.
    size: AtomicU32,
    /// Milliseconds since `epoch` of the last `request()` call; 0 = no
    /// pending request (never requested, or already consumed).
    last_update_ms: AtomicU64,
}

impl PendingResize {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(PendingResizeInner {
                epoch: Instant::now(),
                size: AtomicU32::new(0),
                last_update_ms: AtomicU64::new(0),
            }),
        }
    }

    fn now_ms(&self) -> u64 {
        self.inner.epoch.elapsed().as_millis() as u64
    }

    /// Record a resize request "now", superseding any not-yet-settled
    /// request — only the most recent size in a drag matters.
    pub fn request(&self, width: u16, height: u16) {
        self.inner
            .size
            .store(pack_size(width, height), Ordering::Relaxed);
        // max(1) so a request at t≈0 isn't mistaken for "none pending".
        self.inner
            .last_update_ms
            .store(self.now_ms().max(1), Ordering::Relaxed);
    }

    /// True if a request is outstanding (settled or not yet). The capture
    /// loop uses this to decide whether to poll on a bounded timeout instead
    /// of blocking indefinitely on the next camera sample.
    pub fn has_pending(&self) -> bool {
        self.inner.last_update_ms.load(Ordering::Relaxed) != 0
    }

    /// Discard any pending resize request (e.g. from a previous connection).
    pub fn clear(&self) {
        self.inner.last_update_ms.store(0, Ordering::Relaxed);
    }

    /// If a request has been outstanding for at least `debounce` with no
    /// newer request superseding it, consume and return it. Returns `None`
    /// if nothing is pending or it hasn't settled yet.
    pub fn take_settled(&self, debounce: Duration) -> Option<(u16, u16)> {
        let last_ms = self.inner.last_update_ms.load(Ordering::Relaxed);
        if last_ms == 0 {
            return None;
        }
        if self.now_ms().saturating_sub(last_ms) < debounce.as_millis() as u64 {
            return None;
        }
        // Only consume if nothing newer raced in since we read `last_ms`.
        if self
            .inner
            .last_update_ms
            .compare_exchange(last_ms, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        Some(unpack_size(self.inner.size.load(Ordering::Relaxed)))
    }
}

impl Default for PendingResize {
    fn default() -> Self {
        Self::new()
    }
}

/// Live session desktop size, shared by every component that must agree on
/// it: `CaptureDisplay` (SCK capture size + `RdpServerDisplay::size`),
/// `MacInputHandler` (mouse-coordinate scaling), and the H.264 `Gfx`
/// pipeline (EGFX surface + encoder dimensions). Starts at the size resolved
/// in `main.rs`; mutated only by `request_initial_size` when the
/// client-resolution auto-adopt is active. Packed into one `AtomicU32`
/// (width << 16 | height) so readers on the per-event input path get a
/// coherent pair without a lock.
#[derive(Clone)]
pub struct SharedDesktopSize {
    packed: Arc<AtomicU32>,
    /// True when capture is letterboxing/pillarboxing (preserving the Mac's
    /// aspect ratio inside a differently-shaped client frame) rather than
    /// stretching to fill. `input.rs` reads this so mouse coords map into the
    /// centered content sub-rect instead of the whole frame.
    letterbox: Arc<AtomicBool>,
}

impl SharedDesktopSize {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            packed: Arc::new(AtomicU32::new(pack_size(width, height))),
            letterbox: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn get(&self) -> (u16, u16) {
        unpack_size(self.packed.load(Ordering::Relaxed))
    }

    pub fn set(&self, width: u16, height: u16) {
        self.packed
            .store(pack_size(width, height), Ordering::Relaxed);
    }

    pub fn set_letterbox(&self, on: bool) {
        self.letterbox.store(on, Ordering::Relaxed);
    }

    pub fn letterbox(&self) -> bool {
        self.letterbox.load(Ordering::Relaxed)
    }
}

/// Live RDP-session counter. ironrdp_server calls `RdpServerDisplay::updates()`
/// once per accepted client connection and drops the returned stream when the
/// connection ends, so wrapping that stream is the natural place to count
/// "how many clients are currently consuming our frames." Used by the
/// `--detach-primary` session-transition watcher in `main.rs` to disable the
/// physical displays only while at least one client is connected, and re-
/// attach them as soon as the last client disconnects.
#[derive(Clone, Default)]
pub struct SessionTracker {
    pub count: Arc<AtomicUsize>,
    /// Notified whenever `count` changes. `tokio::sync::Notify` is
    /// edge-triggered; we wake one waiter per state transition, which
    /// is what the watchdog needs.
    pub notify: Arc<Notify>,
}

impl SessionTracker {
    fn enter(&self) {
        let prev = self.count.fetch_add(1, Ordering::SeqCst);
        tracing::info!(prev, now = prev + 1, "SessionTracker::enter");
        self.notify.notify_one();
    }
    fn leave(&self) {
        let prev = self.count.fetch_sub(1, Ordering::SeqCst);
        tracing::info!(prev, now = prev.saturating_sub(1), "SessionTracker::leave");
        self.notify.notify_one();
    }
}

/// Wraps an `RdpServerDisplayUpdates` so its lifetime drives a
/// `SessionTracker`. The inner trait is what ironrdp_server polls;
/// our wrapper just forwards `next_update` and bumps the counter on
/// new/drop. Zero overhead per frame — only construction and drop touch
/// the atomic.
struct CountedUpdates {
    // `+ Send` so `next_update`'s async future is Send (ironrdp_server uses
    // it under tokio::select!). The concrete inner types satisfy Send;
    // the trait object would otherwise lose it.
    inner: Box<dyn RdpServerDisplayUpdates + Send>,
    tracker: SessionTracker,
}

impl CountedUpdates {
    fn new(inner: Box<dyn RdpServerDisplayUpdates + Send>, tracker: SessionTracker) -> Self {
        tracker.enter();
        Self { inner, tracker }
    }
}

impl Drop for CountedUpdates {
    fn drop(&mut self) {
        self.tracker.leave();
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for CountedUpdates {
    async fn next_update(&mut self) -> Result<Option<DisplayUpdate>> {
        self.inner.next_update().await
    }
}

pub struct CaptureDisplay {
    /// Session desktop size — shared with the input handler and the H.264
    /// pipeline so all three stay in sync when `auto_size` adopts the
    /// client's requested resolution.
    pub desktop_size: SharedDesktopSize,
    /// Adopt the resolution the client asks for (its Confirm Active bitmap
    /// capset, e.g. mstsc full-screen at 1920×1080) instead of always
    /// serving the size resolved at startup. Serving the client's exact
    /// resolution means the client never rescales the decoded video —
    /// client-side rescaling on mstsc costs typing latency and, with
    /// `--enable-h264`, audio desync. Enabled by default on the
    /// mirror-primary path when no explicit `--width`/`--height`/`--hidpi`
    /// was given; `--no-client-resolution` opts out.
    ///
    /// The actual size negotiation happens in the vendored
    /// `ironrdp-acceptor` (`honor_client_desktop_size`, wired via
    /// `RdpServer::set_honor_client_desktop_size`): the client's true
    /// request is only visible in its GCC Client Core Data, and the
    /// acceptor commits a size in Demand Active before any server code
    /// runs. This flag's job is the receiving end — adopt the negotiated
    /// size (echoed back through `request_initial_size`) into
    /// `desktop_size` so capture, input scaling, and the H.264 pipeline
    /// all serve it.
    pub auto_size: bool,
    /// Opt out of aspect-preserving letterbox on the auto-size path: stretch the
    /// Mac screen to fill the client frame (the old default) instead of adding
    /// black bars. Only relevant when `auto_size` is scaling to a non-native
    /// aspect; ignored otherwise.
    pub stretch: bool,
    pub fps: u32,
    /// `Some(CGDirectDisplayID)` captures that specific display (e.g. a
    /// `VirtualDisplay`); `None` captures the first SCK display, which
    /// is the user's primary panel. SCK's enumeration order isn't
    /// formally documented as "main first," but in practice it is —
    /// and we only fall through to it when the caller didn't ask for
    /// anything specific.
    pub display_id: crate::virtual_display::DisplayIdCell,
    /// Target display's logical size in points — fed through to
    /// `CursorState` for the (currently disabled) position-polling
    /// path. Caller queries it from `CGDisplay::main()` for the
    /// primary path, or from `VirtualDisplay::size_pts()`.
    pub screen_size_pts: (f64, f64),
    /// True when serving a `--virtual-display`. On disconnect the capture
    /// session warps the cursor back onto the primary physical display, so it
    /// isn't left stranded in the (off-panel) virtual-display coordinate region.
    pub warp_cursor_home: bool,
    /// User-facing cursor size multiplier (`--cursor-scale`, default 1.0).
    /// Multiplies the automatic backing→session pointer downscale; lets the
    /// user enlarge the pointer for comfort without affecting hotspot accuracy.
    pub cursor_scale: f64,
    /// Optional session tracker — when `Some`, the returned
    /// `RdpServerDisplayUpdates` is wrapped so its lifetime bumps the
    /// counter that drives the `--detach-primary` session-transition
    /// watcher. `None` disables the wrap entirely (zero overhead).
    pub session_tracker: Option<SessionTracker>,
    /// EGFX/H.264 frame sink (macOS-only, opt-in via `--enable-h264`). When
    /// `Some`, every captured SCK frame is submitted to the H.264 encoder; once
    /// EGFX has negotiated, the legacy BitmapUpdate path is suppressed and the
    /// display is served entirely over EGFX.
    #[cfg(target_os = "macos")]
    pub gfx: Option<crate::h264::Gfx>,
    /// On-demand-keyframe tuning (`--keyframe-on-change` and its threshold
    /// flags). When disabled, the periodic `--keyframe-interval` is the only IDR
    /// driver besides the forced first frame.
    pub keyframe_on_change: KeyframeOnChange,
    /// Shared mouse-click hint, used only when `keyframe_on_change.enabled`. Lets
    /// the H.264 path lower its keyframe threshold briefly after a click — see
    /// [`ClickSignal`].
    pub click_signal: Option<ClickSignal>,
    /// Trailing flush frames re-sent after the last change to drain mstsc's
    /// presentation buffer (`--flush-frames`; EGFX/H.264 path only). 0 disables.
    pub flush_frames: u32,
    /// Shared "client minimized" flag from the vendor server's
    /// `SuppressOutput` handler. When set, `next_update` short-circuits
    /// (no SCK pull, no encode, no ship) and waits on a short timer
    /// until the flag clears, at which point the H.264 path forces an
    /// IDR keyframe so the client can resume from a clean reference
    /// frame. `None` disables the gate entirely (single-binary builds
    /// where the server doesn't expose the handle — e.g., the non-macOS
    /// stub).
    pub display_suppressed: Option<Arc<AtomicBool>>,
    /// Client-driven live-resize request in flight (MS-RDPEDISP monitor
    /// layout — the client resized its window mid-session). `request_layout`
    /// writes to it; the capture loop polls + debounces it into an actual
    /// `DisplayUpdate::Resize` (with an EGFX state reset first on the H.264
    /// path — see `Gfx::reset_for_live_resize`). Works on the auto-adopt
    /// path (both codec paths) and, via `virtual_display` below, on the
    /// virtual-display path.
    pub pending_resize: PendingResize,
    /// Operator ceiling for a live client-requested resize (`--max-client-size`),
    /// mirroring the connect-time cap the vendored acceptor applies. `None` =
    /// no cap beyond the protocol max (still enforced by `adopt_client_size`).
    pub max_client_size: Option<DesktopSize>,
    /// Set by the capture loop just before it emits a server-driven
    /// `DisplayUpdate::Resize` (blank recovery's same-size reactivate, or a
    /// settled `pending_resize`); consumed by `request_initial_size` on the
    /// very next call to skip re-adopting the client's reactivation-echo
    /// size. See `request_initial_size`'s doc comment for why this exists.
    pub suppress_next_adopt: Arc<AtomicBool>,
    /// The Ctrl+Alt+Shift+R resync request (raised by the input handler);
    /// the capture loop consumes its video half by forcing an IDR.
    pub resync: crate::resync::ResyncSignal,
    /// The `--virtual-display` this session serves, when there is one.
    /// Shared with `main.rs`, which created it. Enables live client-driven
    /// resize on the virtual-display path:
    /// `request_layout` accepts the request even though `auto_size` is
    /// pinned off there, and `updates()` re-modes the display to match
    /// `desktop_size` before each capture stream is built.
    pub virtual_display: Option<Arc<std::sync::Mutex<crate::virtual_display::VirtualDisplay>>>,

    /// The `--capture-primary` blanking guard (shared with main.rs), so a live
    /// re-mode can **re-assert the gamma-black** after it: a display
    /// reconfiguration resets gamma tables, un-blanking the physical panel
    /// (the desktop shows through on resize). `None` unless `--capture-primary`
    /// is active. See `sync_virtual_display`.
    pub captured_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::CapturedPrimary>>>>,

    /// The `--shield-primary` blanking guard (shared with main.rs), re-fitted
    /// after a live re-mode for the same reason as `captured_primary` above —
    /// but a weaker one. A shield WINDOW survives a display reconfiguration
    /// (that's the point of the mode), so this is not required for correctness
    /// the way the gamma re-assert is. It is wired anyway because the helper's
    /// own `didChangeScreenParameters` observer cannot be trusted here: this
    /// codebase already established that the private `CGVirtualDisplay
    /// applySettings` re-mode does NOT emit a public display-reconfiguration
    /// event (a `CGDisplayRegisterReconfigurationCallback` never fired across
    /// many resizes — see the removed-callback NOTE in virtual_display/mod.rs),
    /// so the AppKit notification very likely does not fire either. Re-fitting
    /// from the capture path does not depend on any notification. `None` unless
    /// `--shield-primary` is active.
    pub shielded_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::ShieldedPrimary>>>>,
    /// Client-advertised scale/platform from the negotiator's handshake hook.
    /// `None` = negotiator not wired (tests / legacy paths).
    pub client_advert: Option<Arc<crate::negotiator::handler::ClientAdvert>>,
    /// Display plan currently applied to the virtual display. Shared behind a
    /// mutex so the blocking sync task updates it even if `updates()` is
    /// cancelled mid-await by a newer connection.
    pub applied_plan: Arc<std::sync::Mutex<Option<crate::negotiator::display::DisplayPlan>>>,
    /// Monotonic generation bumped before spawning each `DisplaySyncBundle` in
    /// `updates()`. An evicted connection's blocking sync task checks this on
    /// lock entry and before every shared write or display change so it cannot
    /// clobber a newer connection.
    pub sync_gen: Arc<AtomicU64>,
    /// Capture tasks for a multi-monitor session's extra displays.
    #[cfg(target_os = "macos")]
    pub extra_capture: Vec<tokio::task::JoinHandle<()>>,
}

/// Look up the primary display's pixel dimensions via ScreenCaptureKit.
///
/// Returns `None` on non-macOS targets so the caller can fall back to a stub
/// default. On macOS, failures surface as `Err` because they almost always
/// mean Screen Recording permission is missing — that's a setup problem the
/// user needs to see, not silently paper over.
pub async fn primary_display_size() -> Result<Option<(u16, u16)>> {
    #[cfg(target_os = "macos")]
    {
        use anyhow::{anyhow, Context};
        use screencapturekit::async_api::AsyncSCShareableContent;

        let content = AsyncSCShareableContent::get().await.map_err(|e| {
            anyhow!("AsyncSCShareableContent::get failed (Screen Recording permission?): {e:?}")
        })?;
        let displays = content.displays();
        let display = displays.first().context("no displays available")?;
        let w = u16::try_from(display.width()).context("display width > u16")?;
        let h = u16::try_from(display.height()).context("display height > u16")?;
        Ok(Some((w, h)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

/// Decide whether the auto-size path should adopt the client's requested
/// desktop size. Pure (no platform deps, no shared state) so it's unit-tested
/// on every target.
///
/// With `auto_size` on, the vendored acceptor has already negotiated the
/// client's requested size (from its Client Core Data) in Demand Active, and
/// the `client` size here is the client's Confirm Active echo of that. We adopt
/// it so capture, input scaling, and the H.264 pipeline all serve the
/// negotiated resolution. The `200..=8192` band is the protocol-legal desktop
/// range (MS-RDPBCGR); an echo outside it is garbage we refuse to adopt, and a
/// no-op echo (already current) needs no change.
///
/// Returns `Some(adopted)` to switch, or `None` to keep the current size.
fn adopt_client_size(
    auto_size: bool,
    current: (u16, u16),
    client: DesktopSize,
) -> Option<DesktopSize> {
    if !auto_size || !(200..=8192).contains(&client.width) || !(200..=8192).contains(&client.height)
    {
        return None;
    }
    // H.264 4:2:0 codes the picture in 2-pixel units, so an odd width or height
    // can't be represented exactly; serve the even size one pixel smaller.
    let even = DesktopSize {
        width: client.width & !1,
        height: client.height & !1,
    };
    ((even.width, even.height) != current).then_some(even)
}

#[async_trait::async_trait]
impl RdpServerDisplay for CaptureDisplay {
    async fn size(&mut self) -> DesktopSize {
        let (width, height) = self.desktop_size.get();
        DesktopSize { width, height }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        let (width, height) = self.desktop_size.get();

        // This call also fires on every deactivation-reactivation, not just
        // the initial connect — including one WE just triggered (blank
        // recovery's same-size reactivate, or a client-driven live resize
        // via `pending_resize`). Empirically (live Windows App test,
        // 2026-07-09), the client's Confirm Active bitmap capset during such
        // a reactivation does NOT echo the size we just told it to use in
        // Demand Active — it reports some other value (looked like its
        // original connect-time size). Treating that as a fresh client
        // request re-adopts the wrong size and immediately undoes the
        // resize we just applied. So: when we ourselves armed this
        // reactivation, trust `desktop_size` (already set by the capture
        // loop before it emitted `DisplayUpdate::Resize`) and skip the
        // adopt entirely for this one call.
        if self.suppress_next_adopt.swap(false, Ordering::Relaxed) {
            tracing::debug!(
                width,
                height,
                echoed_client_w = client_size.width,
                echoed_client_h = client_size.height,
                "reactivation we triggered ourselves — keeping the server-driven \
                 size, not re-adopting the client's capset echo"
            );
            return DesktopSize { width, height };
        }

        if let Some(adopted) = adopt_client_size(self.auto_size, (width, height), client_size) {
            tracing::info!(
                client_w = adopted.width,
                client_h = adopted.height,
                prev_w = width,
                prev_h = height,
                "serving client-requested desktop resolution \
                 (--no-client-resolution disables)"
            );
            self.desktop_size.set(adopted.width, adopted.height);
            return adopted;
        }
        DesktopSize { width, height }
    }

    /// Handle a client-driven live resize (MS-RDPEDISP monitor layout — the
    /// client resized its window). The connect-time auto-adopt path only
    /// negotiates a size once, in `request_initial_size`; this is the
    /// live-in-session counterpart, wired through the vendored server's
    /// already-unconditional `DisplayControlServer` DVC (it decodes the PDU
    /// and calls this on every layout change — the default trait impl is a
    /// no-op debug log, which is why this used to silently do nothing).
    ///
    /// Engages on the auto-adopt path (mirrors `request_initial_size`) AND on
    /// the virtual-display path (`virtual_display` is `Some` — the display
    /// itself is re-moded to the requested size in `updates()`, so the
    /// session stays a 1:1 native capture at the new size). Still a no-op
    /// for a pinned size (`--width`/`--height`/`--hidpi` without a vd).
    /// Debounced by the capture loop via `pending_resize` so a window drag
    /// (many PDUs/sec) produces one resize, not one per tick. Both codec
    /// paths ride the same core deactivation-reactivation; on the EGFX
    /// (`--enable-h264`) path the capture loop additionally resets the
    /// per-connection surface/encoder state first so the post-reactivation
    /// rebuild starts from scratch at the new size — see
    /// `Gfx::reset_for_live_resize`'s doc comment for why (a channel-level
    /// surface swap without the core reactivation was tried first and was
    /// visually broken on a real client).
    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        let resizable = self.auto_size || self.virtual_display.is_some();
        if !resizable {
            tracing::debug!(
                "client requested a live resize (window drag) but the session size \
                 is pinned (--no-client-resolution, or an explicit \
                 --width/--height/--hidpi without a virtual display) — ignoring"
            );
            return;
        }

        let Some(monitor) = layout
            .monitors()
            .iter()
            .find(|m| m.is_primary())
            .or_else(|| layout.monitors().first())
        else {
            tracing::debug!("client sent a monitor layout with no monitors — ignoring");
            return;
        };

        let (w, h) = monitor.dimensions();
        // Record the scale the client reports for this monitor (spec §7.2) and,
        // when only the scale changed (window dragged to a monitor with another
        // DPI), still request a re-mode at the current size.
        let scale_changed = match self.client_advert.as_ref() {
            Some(advert) => {
                let new_scale = monitor.desktop_scale_factor().unwrap_or(0);
                advert.scale_pct.swap(new_scale, Ordering::Relaxed) != new_scale
            }
            None => false,
        };
        let (Ok(mut width), Ok(mut height)) = (u16::try_from(w), u16::try_from(h)) else {
            tracing::warn!(
                w,
                h,
                "client-requested monitor size out of range — ignoring"
            );
            return;
        };

        if let Some(max) = self.max_client_size {
            width = width.min(max.width);
            height = height.min(max.height);
        }

        let (cur_w, cur_h) = self.desktop_size.get();
        let Some(adopted) =
            adopt_client_size(resizable, (cur_w, cur_h), DesktopSize { width, height })
        else {
            if scale_changed {
                tracing::info!(
                    cur_w,
                    cur_h,
                    "client scale changed — re-planning the display (debounced)"
                );
                self.pending_resize.request(cur_w, cur_h);
            }
            return; // no-op: unchanged, or outside the protocol-legal band
        };

        tracing::info!(
            client_w = adopted.width,
            client_h = adopted.height,
            prev_w = cur_w,
            prev_h = cur_h,
            "client resized its window — resizing the session (debounced)"
        );
        self.pending_resize.request(adopted.width, adopted.height);
    }

    async fn updates(&mut self) -> Result<Box<dyn RdpServerDisplayUpdates>> {
        // Run synchronous virtual-display work on a blocking thread so the
        // server's async select! loop keeps accepting connections and evicting
        // stale ones during a 12-40 s helper create/re-mode.
        let (width, height, interim, vd_backing_px) = if let Some(vd) = self.virtual_display.clone()
        {
            let my_gen = self.sync_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let bundle = DisplaySyncBundle {
                desktop_size: self.desktop_size.clone(),
                virtual_display: vd,
                client_advert: self.client_advert.clone(),
                applied_plan: self.applied_plan.clone(),
                pending_resize: self.pending_resize.clone(),
                resync: self.resync.clone(),
                has_session_tracker: self.session_tracker.is_some(),
                captured_primary: self.captured_primary.clone(),
                shielded_primary: self.shielded_primary.clone(),
                #[cfg(target_os = "macos")]
                gfx: self.gfx.clone(),
                sync_gen: self.sync_gen.clone(),
                my_gen,
                my_conn_seq: self.client_advert.as_ref().map(|a| a.connection_seq()),
            };
            let out = tokio::task::spawn_blocking(move || bundle.sync())
                .await
                .map_err(|e| anyhow::anyhow!("virtual display sync task failed: {e}"))?;
            self.screen_size_pts = out.screen_size_pts;
            (out.size.0, out.size.1, out.interim, out.vd_backing_px)
        } else {
            let (w, h) = self.desktop_size.get();
            (w, h, false, None)
        };
        // Multi-monitor: this stream captures only the primary monitor.
        let layout = crate::multimon::current();
        let (width, height) = layout.as_ref().map_or((width, height), |l| l.monitors[0].size);
        #[cfg(target_os = "macos")]
        {
            for task in self.extra_capture.drain(..) {
                task.abort();
            }
            if let (Some(l), Some(gfx)) = (layout.as_ref(), self.gfx.as_ref()) {
                self.extra_capture = l.monitors[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, m)| crate::capture_extra::spawn(i, *m, self.fps, gfx.clone()))
                    .collect();
            }
        }
        self.build_updates(width, height, interim, vd_backing_px)
            .await
    }
}

/// Whether a blocking display-sync task started at generation `mine` has been
/// superseded by a newer `updates()` call (`current != mine`).
fn sync_superseded(mine: u64, current: u64) -> bool {
    current != mine
}

/// Whether `complete_pending_swap` should block waiting for an in-flight
/// background build. New connections normally wait so they don't race the
/// build, unless the live display already satisfies the new plan and the
/// pending build does not — in which case the new connection proceeds at once
/// and the unwanted build is discarded when it arrives.
fn should_block_for_swap(may_replace: bool, live_satisfies: bool, pending_matches: bool) -> bool {
    may_replace && !(live_satisfies && !pending_matches)
}

/// Whether an in-flight background build is unwanted because the live display
/// already satisfies the session plan and the pending build does not.
fn should_discard_pending_swap(live_satisfies: bool, pending_matches: bool) -> bool {
    live_satisfies && !pending_matches
}

/// Fallback session size when `sync_virtual_display` fails to apply a plan or
/// resize: prefer the last applied plan's capture size, else the display's
/// known backing pixel size rounded down to even (H.264 4:2:0 requires even
/// dimensions), else keep the requested size. Never falls back to `size_pts()`
/// (which is in points and may be odd).
fn fallback_size_on_sync_err(
    applied_plan: Option<&crate::negotiator::display::DisplayPlan>,
    known_backing_px: Option<(u32, u32)>,
    requested: (u16, u16),
) -> (u16, u16) {
    if let Some(p) = applied_plan {
        return (saturate_u16(p.capture_w), saturate_u16(p.capture_h));
    }
    if let Some((pw, ph)) = known_backing_px {
        let w = saturate_u16(pw) & !1;
        let h = saturate_u16(ph) & !1;
        if w >= 2 && h >= 2 {
            return (w, h);
        }
    }
    requested
}

/// Cloneable state moved onto `spawn_blocking` to keep the virtual display's
/// mode in sync with the session without stalling the async accept loop.
struct DisplaySyncBundle {
    desktop_size: SharedDesktopSize,
    virtual_display: Arc<std::sync::Mutex<crate::virtual_display::VirtualDisplay>>,
    client_advert: Option<Arc<crate::negotiator::handler::ClientAdvert>>,
    applied_plan: Arc<std::sync::Mutex<Option<crate::negotiator::display::DisplayPlan>>>,
    pending_resize: PendingResize,
    resync: crate::resync::ResyncSignal,
    has_session_tracker: bool,
    captured_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::CapturedPrimary>>>>,
    shielded_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::ShieldedPrimary>>>>,
    #[cfg(target_os = "macos")]
    gfx: Option<crate::h264::Gfx>,
    sync_gen: Arc<AtomicU64>,
    my_gen: u64,
    /// The connection handshake this sync belongs to (see
    /// `ClientAdvert::connection_seq`); `None` without a negotiator.
    my_conn_seq: Option<u64>,
}

struct DisplaySyncOutput {
    size: (u16, u16),
    screen_size_pts: (f64, f64),
    interim: bool,
    vd_backing_px: Option<(u32, u32)>,
}

impl DisplaySyncBundle {
    fn is_superseded(&self) -> bool {
        // A newer `updates()` call, or a newer connection's handshake that has
        // not reached `updates()` yet (it must keep its new-connection flag).
        sync_superseded(self.my_gen, self.sync_gen.load(Ordering::SeqCst))
            || match (self.my_conn_seq, self.client_advert.as_ref()) {
                (Some(mine), Some(advert)) => sync_superseded(mine, advert.connection_seq()),
                _ => false,
            }
    }

    /// Keep the virtual display's mode in sync with the session size,
    /// returning the (possibly corrected) size to serve along with post-sync
    /// display metadata read under the same `VirtualDisplay` lock.
    fn sync(self) -> DisplaySyncOutput {
        let mut vd = self.virtual_display.lock_or_recover();
        if self.is_superseded() {
            tracing::debug!(
                my_gen = self.my_gen,
                "display sync superseded before start — leaving shared state untouched"
            );
            return DisplaySyncOutput {
                size: self.desktop_size.get(),
                screen_size_pts: vd.size_pts(),
                interim: vd.swap_pending(),
                vd_backing_px: vd.known_mode().map(|(_, _, pw, ph)| (pw, ph)),
            };
        }
        let (width, height) = self.desktop_size.get();
        let size = self.sync_locked(&mut vd, width, height);
        // Always release discarded hosts on every return path (including early returns).
        vd.release_discarded();
        DisplaySyncOutput {
            size,
            screen_size_pts: vd.size_pts(),
            interim: vd.swap_pending(),
            vd_backing_px: vd.known_mode().map(|(_, _, pw, ph)| (pw, ph)),
        }
    }

    fn sync_locked(
        &self,
        vd: &mut crate::virtual_display::VirtualDisplay,
        width: u16,
        height: u16,
    ) -> (u16, u16) {
        // The first sync of a connection may replace a hosted display (new id);
        // nothing has addressed it yet. Reactivations never may.
        let may_replace = self
            .client_advert
            .as_ref()
            .is_some_and(|advert| advert.take_new_connection(self.my_conn_seq));
        // Drop any reactivation or debounced resize armed for a previous
        // connection so it cannot fire spuriously on this one.
        if may_replace {
            #[cfg(target_os = "macos")]
            if let Some(gfx) = self.gfx.as_ref() {
                let _ = gfx.take_reactivate_request();
            }
            self.pending_resize.clear();
        }
        // Multi-monitor (Phase 4a): the primary monitor uses this display; every
        // other monitor gets its own, placed like the client's layout.
        let monitor_plans = if crate::tunables::truthy("MACRDP_MULTIMON") {
            self.client_advert.as_ref().and_then(|a| a.monitor_plans())
        } else {
            None
        };
        if may_replace {
            let extras: Vec<(i32, i32, u32, u32)> = monitor_plans
                .as_ref()
                .map(|plans| {
                    let (x0, y0) = (plans[0].left, plans[0].top);
                    plans[1..]
                        .iter()
                        .map(|m| (m.left - x0, m.top - y0, m.plan.capture_w, m.plan.capture_h))
                        .collect()
                })
                .unwrap_or_default();
            if self.is_superseded() {
                return (width, height);
            }
            let layout = match vd.set_extra_monitors(&extras) {
                Ok(extra_ids) => monitor_plans.as_ref().and_then(|plans| {
                    let rects: Vec<(i32, i32, u16, u16)> = plans
                        .iter()
                        .map(|m| {
                            (
                                m.left,
                                m.top,
                                saturate_u16(m.plan.capture_w),
                                saturate_u16(m.plan.capture_h),
                            )
                        })
                        .collect();
                    let ids: Vec<u32> = std::iter::once(vd.display_id()).chain(extra_ids).collect();
                    crate::multimon::Layout::from_rects(&rects, &ids)
                }),
                Err(e) => {
                    tracing::warn!(error = ?e, "could not set up the extra monitor displays");
                    None
                }
            };
            if self.is_superseded() {
                return (width, height);
            }
            if let Some(l) = layout.as_ref() {
                tracing::info!(union = ?l.union, monitors = ?l.monitors, "multi-monitor layout");
            }
            crate::multimon::set(layout);
        }
        let primary_plan = monitor_plans
            .filter(|_| crate::multimon::current().is_some())
            .map(|plans| plans[0].plan.clone());
        let plan = primary_plan.or_else(|| {
            self.client_advert.as_ref().map(|advert| {
                crate::negotiator::display::plan_display(crate::negotiator::display::ClientMonitor {
                    width_px: u32::from(width),
                    height_px: u32::from(height),
                    desktop_scale_pct: advert.scale_pct.load(Ordering::Relaxed),
                })
            })
        });
        let mut applied_plan = self.applied_plan.lock_or_recover();
        // A new connection checks the previous connection's record of what was
        // applied against the display itself: it may have been swapped,
        // discarded or left at another size since (2026-12-01: a stale record
        // kept a 1194×868 display serving a 3436×2670 session). When the
        // display really is in the planned mode the record stands, so a
        // same-size reconnect still skips the re-mode and its window gather.
        if may_replace {
            // The plan's 1× fallback (Retina not published) is a valid
            // outcome of the same plan, not a mismatch.
            if let Some(modes) = plan.as_ref().and_then(|p| vd.plan_modes(p)) {
                if !modes.iter().any(|&m| vd.is_in_mode(m)) {
                    if self.is_superseded() {
                        return (width, height);
                    }
                    *applied_plan = None;
                }
            }
        }
        // A replacement display built in the background (see
        // `VirtualDisplay::begin_deferred_swap`): a new connection waits for it
        // unless the live display already satisfies the new plan and the
        // pending build does not; a reactivation adopts it once ready.
        let mut swapped = false;
        if vd.swap_pending() {
            if self.is_superseded() {
                return (width, height);
            }
            let wanted = plan.as_ref().and_then(|p| vd.plan_modes(p));
            let wanted_slice = wanted.as_ref().map(|m| &m[..]);
            let live_satisfies = wanted
                .as_ref()
                .is_some_and(|modes| modes.iter().any(|&m| vd.is_in_mode(m)));
            let pending_matches = vd.pending_swap_matches(wanted_slice);
            let block = should_block_for_swap(may_replace, live_satisfies, pending_matches);
            if !block && should_discard_pending_swap(live_satisfies, pending_matches) {
                if self.is_superseded() {
                    return (width, height);
                }
                vd.discard_pending_swap_on_finish();
            } else {
                // An earlier connection may have marked this build unwanted, but
                // this sync no longer qualifies for that: keep it so its finish
                // still wakes the session (it is judged stale or adopted then).
                vd.keep_pending_swap();
            }
            let outcome =
                vd.complete_pending_swap(block, wanted_slice, &|| self.is_superseded());
            // Hand any stale build to its drop thread before anything below can
            // start the next build (it registers as retiring right away too).
            vd.release_discarded();
            let consumed = outcome.is_some();
            match outcome {
                Some(Ok(crate::virtual_display::SwapOutcome::Swapped)) => swapped = true,
                Some(Ok(crate::virtual_display::SwapOutcome::Stale)) => {
                    if self.is_superseded() {
                        return (width, height);
                    }
                    *applied_plan = None;
                }
                Some(Ok(crate::virtual_display::SwapOutcome::Discarded)) => {}
                Some(Err(e)) => {
                    tracing::warn!(error = ?e, "background display host failed — staying on the current display");
                    if self.is_superseded() {
                        return (width, height);
                    }
                    *applied_plan = None;
                    // Really stay: re-applying the plan here would start the same
                    // failing build again, and again on every wake-up. The next
                    // connection re-plans.
                    if !may_replace {
                        return (width, height);
                    }
                }
                None => {}
            }
            if swapped {
                // Audio is bound to the old display; have it rebuild its stream
                // against the new one (video follows via this very rebuild).
                self.resync.request();
                // The shields / capture bookkeeping name the old display.
                let new_id = vd.display_id();
                if let Some(cap) = self.captured_primary.as_ref() {
                    if let Some(g) = cap.lock_or_recover().as_mut() {
                        g.retarget_virtual_display(new_id);
                    }
                }
                if let Some(sh) = self.shielded_primary.as_ref() {
                    if let Some(g) = sh.lock_or_recover().as_mut() {
                        g.retarget_virtual_display(new_id);
                    }
                }
                if self.is_superseded() {
                    return (width, height);
                }
                *applied_plan = None;
            }
            if may_replace && block && consumed {
                if self.is_superseded() {
                    return (width, height);
                }
                #[cfg(target_os = "macos")]
                if let Some(gfx) = self.gfx.as_ref() {
                    let _ = gfx.take_reactivate_request();
                }
            }
        }
        // Tell the display how to reach this session when its replacement is
        // ready. Only with H.264: the legacy path has no reactivation lever.
        // --detach-primary keeps its own record of the display id with no slot
        // here to re-point, so it stays on replace-first.
        #[cfg(target_os = "macos")]
        {
            let can_defer = !self.has_session_tracker
                || self.captured_primary.is_some()
                || self.shielded_primary.is_some();
            if let (true, Some(gfx)) = (can_defer, self.gfx.clone()) {
                if self.is_superseded() {
                    return (width, height);
                }
                // The size is read when the replacement is ready, not now: by then
                // the session may have been resized, and a reactivation at a stale
                // size would resize it back.
                let size = self.desktop_size.clone();
                vd.set_swap_notifier(std::sync::Arc::new(move || {
                    let (w, h) = size.get();
                    gfx.request_display_swap(w, h);
                }));
            }
        }
        // If a swap is still pending after complete_pending_swap returned None
        // (still building, timed out, or unblocked because live already matches),
        // never call apply_plan_with against the pinned/current host; keep
        // serving (width, height) on the interim display.
        if vd.swap_pending() {
            return (width, height);
        }
        let result = match plan.as_ref() {
            // The background host was built at the wanted mode (or its 1×
            // fallback), so there is nothing to re-mode; the steps below
            // (re-anchor, window gather) still need to run on the new display.
            Some(_) if swapped => Ok(()),
            Some(p) => {
                if applied_plan.as_ref() == Some(p) {
                    return (width, height);
                }
                if self.is_superseded() {
                    return (width, height);
                }
                vd.apply_plan_with(p, may_replace).map(|applied| {
                    tracing::info!(
                        target: "macrdp::negotiator",
                        reason = %p.reason,
                        fell_back_to_one_x = applied.fell_back_to_one_x,
                        pixels_w = applied.pixels_w,
                        pixels_h = applied.pixels_h,
                        "display: plan applied"
                    );
                })
            }
            None => {
                let (cur_w, cur_h) = vd.size_pts();
                if (cur_w as u16, cur_h as u16) == (width, height) {
                    return (width, height);
                }
                if self.is_superseded() {
                    return (width, height);
                }
                vd.resize(u32::from(width), u32::from(height))
            }
        };
        // While a replacement is still being built the session runs on the old
        // display; keep the plan unapplied so the swap re-applies it.
        if result.is_ok() && !vd.swap_pending() {
            if self.is_superseded() {
                return (width, height);
            }
            *applied_plan = plan;
        }
        match result {
            Ok(()) => {
                if self.is_superseded() {
                    return (width, height);
                }
                let vd_id = vd.display_id();
                tracing::info!(
                    width,
                    height,
                    display_id = vd_id,
                    "virtual display re-moded to the client-requested session size"
                );
                // TWO post-re-mode fixes for the headless modes, with a
                // deliberate split on WHERE each runs — learned the hard way (each
                // has the OPPOSITE timing need):
                //   1. Re-anchor the vd at (0,0) as the system MAIN display,
                //      SYNCHRONOUSLY here on the capture path. A re-mode drifts the
                //      vd off (0,0) (back to its creation origin), moving the menu
                //      bar + Dock onto the blanked physical panel — they vanish
                //      over RDP. The re-anchor must be IMMEDIATE: done even a few
                //      hundred ms late (off-thread), the Dock has already settled
                //      on the physical panel and doesn't re-follow the main-display
                //      change. It's a fast CG config, so on-path is fine.
                //   2. Gather windows stranded off the re-moded display back onto
                //      it (the Ctrl+Alt+G sweep) — automatic because a resize is
                //      when the user expects their windows to follow. But the
                //      re-anchor is an arrangement change that triggers a
                //      WindowServer RELAYOUT, so the gather must run AFTER that
                //      settles (off-thread, ~0.7 s) and read the FINAL (0,0)
                //      bounds; too soon and it sweeps windows in a coordinate space
                //      that's about to shift → they land off-screen.
                // Headless-only (session_tracker is Some exactly for
                // --capture-primary/--detach-primary, where the vd is the only
                // visible display); skipped for plain --virtual-display, where a
                // window off the vd may be intentionally on the physical panel.
                #[cfg(target_os = "macos")]
                if self.has_session_tracker {
                    // --shield-primary in keep-physical-main mode deliberately
                    // does NOT make the vd the system main display (so the lock
                    // screen stays on the visible physical panel). Re-anchoring
                    // it as main here would undo that on every resize, so skip it.
                    let skip_reanchor = self.shielded_primary.is_some()
                        && crate::virtual_display::shield_keeps_physical_main();
                    if !skip_reanchor {
                        if let Err(e) = vd.reanchor_as_main() {
                            tracing::warn!(error = ?e, "re-anchoring the vd as main after re-mode failed");
                        }
                    }
                    // 0. Re-assert the --capture-primary gamma blanking. The
                    //    re-mode (applySettings) and the re-anchor above are
                    //    display reconfigurations, and macOS RESETS the physical
                    //    panels' gamma tables on a reconfiguration — so the
                    //    all-black blanking installed at connect is lost and the
                    //    desktop shows through on resize. This immediate re-assert
                    //    (after the re-anchor, whose own reconfiguration would
                    //    otherwise undo an earlier one) covers the common case; the
                    //    LATE resets (capture re-engage / a final relayout after the
                    //    session re-enters, ~1 s in — the "quick blink after the
                    //    resize" a polling burst couldn't beat) are handled by the
                    //    post-sweep re-blanks in the thread below. (An event-driven
                    //    re-blank was tried and REMOVED: the private
                    //    CGVirtualDisplay applySettings resets gamma without
                    //    emitting a public reconfiguration event, so the callback
                    //    never fired — see the NOTE in virtual_display/mod.rs.)
                    //    No-op for --detach-primary (slot is None; that mode
                    //    disables the panel, not gamma).
                    if let Some(cap) = self.captured_primary.as_ref() {
                        if let Some(g) = cap.lock_or_recover().as_ref() {
                            let failed = g.reassert_blanking();
                            tracing::info!(
                                failed,
                                "re-asserted capture-primary blanking after re-mode"
                            );
                        }
                    }
                    // Same hook for --shield-primary: re-fit the shield windows to
                    // the panels' new frames. Cheap and idempotent (SHOW
                    // reconciles rather than stacking).
                    if let Some(sh) = self.shielded_primary.as_ref() {
                        if let Some(g) = sh.lock_or_recover().as_ref() {
                            let failed = g.reassert_blanking();
                            tracing::info!(failed, "re-fitted shield windows after re-mode");
                        }
                    }
                    let captured_primary = self.captured_primary.clone();
                    let shielded_primary = self.shielded_primary.clone();
                    std::thread::spawn(move || {
                        // Re-blank after each window-gather sweep. DIAGNOSED from
                        // the callback trace: the vd re-mode resets the physical
                        // gamma WITHOUT emitting a CGDisplay reconfiguration event
                        // (it's the private CGVirtualDisplay applySettings), so an
                        // event-driven re-blank never fires — AND the sync
                        // re-assert on the capture path (before this thread) is
                        // undone ~700 ms later by the gather's own WindowServer
                        // relayout, which re-resets the gamma. That's the "quick
                        // blink a little less than a second after the resize". So
                        // the re-assert has to run AFTER each sweep, here.
                        let reblank = || {
                            if let Some(cap) = captured_primary.as_ref() {
                                if let Some(g) = cap.lock_or_recover().as_ref() {
                                    g.reassert_blanking();
                                }
                            }
                            if let Some(sh) = shielded_primary.as_ref() {
                                if let Some(g) = sh.lock_or_recover().as_ref() {
                                    g.reassert_blanking();
                                }
                            }
                        };
                        // TWO sweeps. The re-anchor's WindowServer relayout can
                        // still be finishing well after the first sweep (it fires
                        // during the reactivation churn, so it's slow) and would
                        // re-strand windows the first sweep just placed — the
                        // "apps flicker then disappear" symptom. A second sweep
                        // after the relayout has fully settled sticks. Robust to
                        // however long the relayout takes; a no-op second sweep is
                        // cheap when the first already stuck.
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        let first = crate::input::gather_windows_onto_display(vd_id);
                        reblank();
                        std::thread::sleep(std::time::Duration::from_millis(1000));
                        let second = crate::input::gather_windows_onto_display(vd_id);
                        reblank();
                        // One more after the relayout has fully settled, in case
                        // the second sweep's relayout also trails.
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        reblank();
                        if first > 0 || second > 0 {
                            tracing::info!(
                                first,
                                second,
                                display_id = vd_id,
                                "gathered stranded windows after live resize (two sweeps)"
                            );
                        }
                    });
                }
                (width, height)
            }
            Err(e) => {
                if self.is_superseded() {
                    tracing::debug!(
                        my_gen = self.my_gen,
                        error = ?e,
                        "virtual display sync failed after being superseded — not clobbering desktop_size"
                    );
                    return (width, height);
                }
                // Keep serving what the display currently shows: the last applied
                // plan's capture size, else the known backing pixel size rounded
                // down to even, else the requested size. Never use size_pts().
                let known_backing = vd.known_mode().map(|(_, _, pw, ph)| (pw, ph));
                let (w, h) = fallback_size_on_sync_err(
                    applied_plan.as_ref(),
                    known_backing,
                    (width, height),
                );
                tracing::warn!(
                    error = ?e,
                    requested_w = width,
                    requested_h = height,
                    fallback_w = w,
                    fallback_h = h,
                    "virtual display live resize failed — keeping the current \
                     display mode and serving its size"
                );
                self.desktop_size.set(w, h);
                (w, h)
            }
        }
    }
}

impl CaptureDisplay {
    /// The body of [`RdpServerDisplay::updates`], parameterized on the final
    /// session size so the virtual-display sync above decides it first.
    async fn build_updates(
        &mut self,
        width: u16,
        height: u16,
        interim: bool,
        known_backing_px: Option<(u32, u32)>,
    ) -> Result<Box<dyn RdpServerDisplayUpdates>> {
        #[cfg(target_os = "macos")]
        let inner: Box<dyn RdpServerDisplayUpdates + Send> = Box::new(
            macos::ScreenCaptureUpdates::start(
                width,
                height,
                self.fps,
                self.display_id.get(),
                self.screen_size_pts,
                known_backing_px,
                self.cursor_scale,
                self.warp_cursor_home,
                self.gfx.clone(),
                self.keyframe_on_change,
                self.click_signal.clone(),
                self.flush_frames,
                self.display_suppressed.clone(),
                self.auto_size || interim,
                self.stretch && !interim,
                self.desktop_size.clone(),
                self.pending_resize.clone(),
                self.suppress_next_adopt.clone(),
                self.resync.clone(),
            )
            .await?,
        );
        #[cfg(not(target_os = "macos"))]
        let inner: Box<dyn RdpServerDisplayUpdates + Send> = {
            let _ = (interim, known_backing_px);
            Box::new(stub::StubUpdates::new(width, height)?)
        };
        Ok(match self.session_tracker.clone() {
            Some(tracker) => Box::new(CountedUpdates::new(inner, tracker)),
            None => inner,
        })
    }
}

/// Max pixels per emitted legacy `BitmapUpdate`. The bitmap encoder packs a
/// whole rect into one update PDU (one RLE rectangle per ~`65535/(w*4)`
/// rows); mstsc renders a single ~1280×720 (≈0.9 MP) update but DROPS a
/// 1920×1080 (≈2.1 MP) one — a per-update size/rectangle-count limit — so
/// the big initial full-frame paint of a virtual display never shows
/// (only the small ticking-clock dirty-rects render). Splitting tall rects
/// into strips at or below this proven-good size keeps every update
/// renderable. FreeRDP accepts either; it just sees more, smaller updates.
///
/// Pure rect math (no platform deps) — lives at file scope so it is
/// unit-tested on every target; `mod macos` reaches it via `use super::*`.
const MAX_BITMAP_UPDATE_PIXELS: u32 = 1280 * 720;

/// Decide the capture scaling mode from the configured session size vs the
/// display's `native` (points) and `backing` (HiDPI pixels) sizes. Pure (no
/// platform deps) so it's unit-tested on every target; complements the input
/// side ([`crate::input`]'s `map_client_to_display`, which consumes the
/// resulting letterbox flag). Returns `(force_full_frame, letterbox)`:
///
/// - `force_full_frame`: SCK is scaling — the configured size matches neither
///   native points NOR backing pixels — so its dirty-rects arrive in source
///   coords and misalign; we must send whole frames. A 1:1 native OR backing
///   capture (the `--hidpi` path) keeps dirty-rects valid, so it's `false`.
/// - `letterbox`: preserve the Mac's aspect ratio with black bars instead of
///   stretching to fill — only when scaling on the auto-size path and `--stretch`
///   is not set. No scaling ⇒ nothing to letterbox.
fn capture_scaling_mode(
    native: (u16, u16),
    backing: (u16, u16),
    configured: (u16, u16),
    auto_size: bool,
    stretch: bool,
) -> (bool, bool) {
    let force_full_frame = !(native == configured || backing == configured);
    let letterbox = force_full_frame && auto_size && !stretch;
    (force_full_frame, letterbox)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn valid_u16_size((w, h): (u32, u32)) -> Option<(u16, u16)> {
    let w = u16::try_from(w).ok()?;
    let h = u16::try_from(h).ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Resolve the display's backing pixel size: prefer WindowServer's live mode,
/// then the helper-reported known mode (when `CGDisplayCopyDisplayMode` is
/// NULL on a swapped/replaced display), finally logical points (`native`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resolve_backing_pixels(
    cg_backing: Option<(u32, u32)>,
    known_backing: Option<(u32, u32)>,
    native: (u16, u16),
) -> (u16, u16) {
    cg_backing
        .and_then(valid_u16_size)
        .or_else(|| known_backing.and_then(valid_u16_size))
        .unwrap_or(native)
}

/// Effective cursor scale multiplier. When serving a 1× display (`backing ==
/// native`) upscaled to a larger session framebuffer (e.g. the 1× point-size
/// fallback for a Retina plan), SkyLight returns a 1× cursor bitmap while SCK
/// upscales the desktop — multiply by the capture scale factor so the cursor
/// is not half-size. Clamped to `[0.1, 8.0]`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn effective_cursor_scale(
    native: (u16, u16),
    backing: (u16, u16),
    session: (u16, u16),
    user_multiplier: f64,
) -> f64 {
    let capture_scale = if backing == native && native.0 > 0 && native.1 > 0 {
        let sx = f64::from(session.0) / f64::from(native.0);
        let sy = f64::from(session.1) / f64::from(native.1);
        sx.min(sy).max(1.0)
    } else {
        1.0
    };
    (user_multiplier * capture_scale).clamp(0.1, 8.0)
}

/// Pixel area of the coordinate space SCK reports `dirty_rects()` in.
/// On a 1:1 capture (`!force_full_frame`) dirty rects match the output buffer;
/// when SCK scales (`force_full_frame`), dirty rects arrive in source backing
/// coordinates, so comparing against `pb` would miscount the dirty fraction by
/// `scale²`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn dirty_area_denominator(force_full_frame: bool, backing: (u16, u16), pb: (u16, u16)) -> u64 {
    let (w, h) = if force_full_frame && backing.0 > 0 && backing.1 > 0 {
        backing
    } else {
        pb
    };
    u64::from(w) * u64::from(h)
}

/// Split a rect into horizontal strips each ≤ [`MAX_BITMAP_UPDATE_PIXELS`].
/// Returns the rect unchanged when it already fits.
fn split_strips(x: u16, y: u16, w: u16, h: u16) -> Vec<(u16, u16, u16, u16)> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    if u32::from(w) * u32::from(h) <= MAX_BITMAP_UPDATE_PIXELS {
        return vec![(x, y, w, h)];
    }
    let strip_rows =
        u16::try_from((MAX_BITMAP_UPDATE_PIXELS / u32::from(w)).max(1)).unwrap_or(u16::MAX);
    let mut out = Vec::new();
    let mut row = 0u16;
    while row < h {
        let sh = strip_rows.min(h - row);
        out.push((x, y + row, w, sh));
        row += sh;
    }
    out
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    use anyhow::{anyhow, Context};
    use screencapturekit::async_api::{AsyncSCShareableContent, AsyncSCStream};
    use screencapturekit::cv::CVPixelBufferLockFlags;
    use screencapturekit::prelude::{
        PixelFormat as SckPixelFormat, SCContentFilter, SCStreamConfiguration, SCStreamOutputType,
    };

    /// How long the shared SuppressOutput flag must remain `true` before
    /// the gate engages. A real minimize lasts seconds-to-minutes and
    /// trips easily; backpressure flaps under heavy local CPU/IO last
    /// tens of ms and are filtered out. 1 second is comfortably between.
    const SUPPRESS_DEBOUNCE: Duration = Duration::from_secs(1);

    pub struct ScreenCaptureUpdates {
        stream: AsyncSCStream,
        pending: std::collections::VecDeque<DisplayUpdate>,
        // Force a full-frame seed on the first sample so the client's
        // bitmap cache starts in a known-good state; SCK's dirty rects
        // for frame 0 may not cover everything.
        seeded: bool,
        // When the configured desktop size differs from the Mac's native
        // display, SCK scales the output internally but emits dirty rects
        // in *source* coordinates — they don't line up with the output
        // buffer. RemoteFx (mstsc) renders the resulting mis-positioned
        // tile updates as a black canvas. Force a full-frame BitmapUpdate
        // every tick in that case; the upstream encoder's framebuffer diff
        // then keeps the actual bandwidth reasonable.
        force_full_frame: bool,
        /// Source display backing pixel dimensions, used by `keyframe_on_change`
        /// so dirty-rect area and total frame area stay in the same space when
        /// SCK is scaling (`force_full_frame == true`).
        source_backing: (u16, u16),
        cursor: CursorState,
        /// Last time the cursor shape was polled (`None` = never → poll
        /// immediately so the client gets its initial pointer). Each poll is a
        /// synchronous `SLSGetGlobalCursorData` WindowServer IPC sitting inline
        /// on the capture/encode path, and shape changes are human-timescale —
        /// so polling is throttled to ~15 Hz instead of once per 60 fps frame.
        /// Time-based, NOT identity-gated, so animated cursors (beachball /
        /// watch) still animate — just at ~15 fps (the identity-gate variant
        /// froze them entirely; see the cursor-animation feedback note).
        last_cursor_poll: Option<Instant>,
        /// EGFX/H.264 frame sink; `None` unless `--enable-h264`.
        gfx: Option<crate::h264::Gfx>,
        /// On-demand-keyframe tuning (`--keyframe-on-change`). When disabled, no
        /// dirty-area work is done for keyframe decisions.
        keyframe_on_change: KeyframeOnChange,
        /// Rising-edge state for `keyframe_on_change`: true means "ready to fire
        /// on the next large change". Cleared when one fires; re-armed once the
        /// dirty area subsides below half the threshold (hysteresis). Stops
        /// sustained churn (e.g. video) from forcing an IDR every frame.
        kf_armed: bool,
        /// Mouse-click hint for the post-click keyframe-threshold drop. Only
        /// consulted when `keyframe_on_change.enabled`.
        click_signal: Option<ClickSignal>,
        /// Interval between SCK frames (1/fps). Doubles as the flush-burst
        /// timeout: when SCK goes idle we wait at most this long before
        /// re-submitting the last frame to drain mstsc's presentation buffer.
        frame_interval: Duration,
        /// How many trailing flush frames to re-send after each change
        /// (`--flush-frames`). Each is a tiny skip-P-frame; mstsc needs ≥2 to
        /// display a frame, default 4 gives margin. 0 disables the burst.
        flush_frames: u32,
        /// Trailing flush re-submits remaining after the last real change
        /// (EGFX/H.264 path only). SCK stops delivering frames on a static
        /// screen, so the last change before a pause (e.g. the final keystroke)
        /// would otherwise sit in mstsc's ~2-frame AVC420 presentation buffer
        /// until the next on-screen change or the periodic keyframe — that's
        /// the "typing follows the keyframe" lag. We re-submit the last frame
        /// `flush_frames` times to push it through within a couple of frame
        /// intervals. Stays 0 (no-op) on the legacy bitmap path.
        flush_remaining: u32,
        /// Last frame submitted to EGFX, re-encoded as cheap skip-P-frames during
        /// a flush burst and used for idle refinement. A retained reference to
        /// the capture buffer, not a copy: copying it cost a full frame (~9 MB at
        /// 1718×1334) on every submitted frame (2026-10-01 profile).
        last_frame: Option<screencapturekit::cv::CVPixelBuffer>,
        /// Shared "client minimized" flag — see [`super::CaptureDisplay::display_suppressed`].
        /// `None` disables the gate.
        display_suppressed: Option<Arc<AtomicBool>>,
        /// Last observed value of `display_suppressed`, used to detect the
        /// false→true→false transition. On the un-suppress edge we force an
        /// IDR keyframe so the client resumes from a fresh reference frame
        /// (the P-frames we would have sent during the suppress depend on a
        /// state mstsc no longer has).
        was_suppressed: bool,
        /// Local "first observed suppress=true" timestamp for debouncing.
        /// `None` while the shared flag reads `false`; set to `Some(Instant::now())`
        /// the first iteration we read `true`. The suppress gate only fires
        /// after `elapsed >= SUPPRESS_DEBOUNCE` — so a real multi-second
        /// minimize trips it normally, but transient flaps under wire
        /// pressure (mstsc backs off for tens of ms when the encoded backlog
        /// is too large, then resumes) don't. Without this, those flaps
        /// stop/start the video pipeline rapidly under heavy local CPU/IO
        /// (cargo build) and the audio mute thrashes — both audible as
        /// stutter even though no real minimize happened.
        suppressed_since: Option<Instant>,
        /// True once the EGFX/H.264 encoder has accepted at least one
        /// frame for this session (i.e., `gfx.submit_bgra` returned
        /// `Ok(true)`). The suppress gate is a no-op until this is set —
        /// mstsc's normal connect handshake includes a
        /// `SuppressOutput { None }` *before* its display surface is
        /// fully initialized, and stopping the first EGFX frame from
        /// going through leaves mstsc with nothing to display + a
        /// half-initialized surface that doesn't recover when we
        /// un-suppress. FreeRDP doesn't do this. Tracking
        /// "we've delivered the first frame" gives us a clean
        /// "client is fully wired up" signal that's stricter than just
        /// "connected" but cheap to maintain.
        first_egfx_frame_sent: bool,
        /// When capturing a virtual display, the RDP session drives the cursor
        /// into that display's slot of the global coordinate space (to the
        /// right of / beyond the physical panels). On disconnect the cursor is
        /// stranded there — off every physical screen — until the virtual
        /// display is removed. When set, `Drop` warps the cursor back onto the
        /// primary physical display so the local Mac stays usable. Only set on
        /// the `--virtual-display` path.
        warp_cursor_home: bool,
        /// Client-driven live-resize request (window drag), debounced — see
        /// `super::CaptureDisplay::pending_resize`. Polled once per loop
        /// iteration; once settled, changes `desktop_size` and returns a
        /// `DisplayUpdate::Resize` — the same core-reactivation route as the
        /// blank-recovery case above, but actually changing the size. On the
        /// EGFX path the per-connection surface/encoder state is reset first
        /// (`Gfx::reset_for_live_resize`) so the post-reactivation rebuild
        /// starts from scratch at the new size.
        pending_resize: PendingResize,
        /// The shared session size, so a settled `pending_resize` can be
        /// written back into it before emitting `DisplayUpdate::Resize` —
        /// input scaling and the H.264 pipeline (via `Gfx::desktop_size`) read
        /// this cell directly, so it must be current before the reactivation
        /// round-trips back through `request_initial_size`.
        desktop_size: SharedDesktopSize,
        /// See `CaptureDisplay::suppress_next_adopt`. Set right before this
        /// loop returns a server-driven `DisplayUpdate::Resize`, so the
        /// reactivation's `request_initial_size` call doesn't re-adopt
        /// whatever size the client's Confirm Active echoes.
        suppress_next_adopt: Arc<AtomicBool>,
        /// See `CaptureDisplay::resync`.
        resync: crate::resync::ResyncSignal,
    }

    impl ScreenCaptureUpdates {
        #[allow(clippy::too_many_arguments)]
        pub async fn start(
            width: u16,
            height: u16,
            fps: u32,
            target_display_id: Option<u32>,
            screen_size_pts: (f64, f64),
            known_backing_px: Option<(u32, u32)>,
            cursor_scale_multiplier: f64,
            warp_cursor_home: bool,
            gfx: Option<crate::h264::Gfx>,
            keyframe_on_change: KeyframeOnChange,
            click_signal: Option<ClickSignal>,
            flush_frames: u32,
            display_suppressed: Option<Arc<AtomicBool>>,
            auto_size: bool,
            stretch: bool,
            desktop_size: SharedDesktopSize,
            pending_resize: PendingResize,
            suppress_next_adopt: Arc<AtomicBool>,
            resync: crate::resync::ResyncSignal,
        ) -> Result<Self> {
            let content = AsyncSCShareableContent::get()
                .await
                .map_err(|e| anyhow!("AsyncSCShareableContent::get failed (likely Screen Recording permission denied): {e:?}"))?;

            let displays = content.displays();
            let display = match target_display_id {
                Some(id) => displays
                    .iter()
                    .find(|d| d.display_id() == id)
                    .with_context(|| {
                        format!(
                            "SCK enumeration has no display with id={id} — the \
                             virtual display didn't register, or the WindowServer \
                             hasn't picked it up yet. SCK sees: [{}]",
                            displays
                                .iter()
                                .map(|d| format!(
                                    "id={} {}x{}",
                                    d.display_id(),
                                    d.width(),
                                    d.height()
                                ))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })?,
                None => displays.first().context("no displays available")?,
            };

            let native_w = u16::try_from(display.width()).context("display width > u16")?;
            let native_h = u16::try_from(display.height()).context("display height > u16")?;
            // Backing (Retina) pixel size of this display. Capturing at EITHER
            // the logical point size (native_w/h) or the backing pixel size
            // (the `--hidpi` path) is a 1:1 native capture — SCK delivers the
            // panel's own pixels and its dirty-rects line up with our
            // framebuffer. Only a size matching neither (explicit
            // --width/--height that asks SCK to scale) forces full frames,
            // because then dirty-rects arrive in source coords and misalign.
            let cg_backing = {
                use core_graphics::display::CGDisplay;
                CGDisplay::new(display.display_id())
                    .display_mode()
                    .and_then(|m| {
                        Some((
                            u32::try_from(m.pixel_width()).ok()?,
                            u32::try_from(m.pixel_height()).ok()?,
                        ))
                    })
            };
            let (backing_w, backing_h) =
                resolve_backing_pixels(cg_backing, known_backing_px, (native_w, native_h));
            // See `capture_scaling_mode`: full frames when SCK scales (configured
            // size matches neither native points nor backing pixels), and
            // letterbox vs stretch on the auto-size path.
            let (force_full_frame, letterbox) = capture_scaling_mode(
                (native_w, native_h),
                (backing_w, backing_h),
                (width, height),
                auto_size,
                stretch,
            );
            desktop_size.set_letterbox(letterbox);
            if force_full_frame {
                tracing::warn!(
                    requested_w = width,
                    requested_h = height,
                    native_w,
                    native_h,
                    backing_w,
                    backing_h,
                    aspect_mode = if letterbox { "letterbox" } else { "stretch" },
                    "configured size != native points or backing; SCK dirty rects are in \
                     source coords and would misalign — sending full frames every tick \
                     (higher bandwidth)"
                );
            }

            let filter = SCContentFilter::create()
                .with_display(display)
                .with_excluding_windows(&[])
                .build();

            let config = SCStreamConfiguration::new()
                .with_width(u32::from(width))
                .with_height(u32::from(height))
                .with_pixel_format(SckPixelFormat::BGRA)
                .with_fps(fps)
                // Hide the macOS cursor in the captured framebuffer; we forward
                // it separately as RGBAPointer so the client renders its own
                // (real-shape) cursor without doubling up.
                .with_shows_cursor(false)
                // Aspect handling on a scaling (non-native) capture:
                //   * letterbox=false (default for explicit --width/--height, or
                //     auto-size + --stretch): stretch the source to fill the
                //     output exactly — no black bars, but distorts on aspect
                //     mismatch.
                //   * letterbox=true (auto-size default): preserve the Mac's
                //     aspect ratio, padding with black bars. input.rs maps mouse
                //     coords into the centered content sub-rect to keep clicks
                //     aligned (the stretch path needs no such correction, which
                //     is why fill used to be the only mode).
                //
                // Apple replaced `scalesToFit` with `preservesAspectRatio`
                // (inverse semantics) in macOS 14; on 14+ the newer property is
                // what takes effect. `scales_to_fit(true)` stays set so the
                // source scales to the output either way; `preserves_aspect_ratio`
                // is the knob that picks letterbox vs stretch.
                .with_scales_to_fit(true)
                .with_preserves_aspect_ratio(letterbox);

            let stream = AsyncSCStream::new(&filter, &config, 4, SCStreamOutputType::Screen);
            stream
                .start_capture()
                .map_err(|e| anyhow!("SCStream::start_capture failed: {e:?}"))?;

            // Cursor scale = session framebuffer px ÷ display backing px.
            // SkyLight hands the cursor back at the display's backing pixels;
            // the client draws the pointer 1:1 against our framebuffer, so on
            // a Retina panel running at logical points (default, no --hidpi)
            // the raw cursor is 2× oversized with a 2×-off hotspot. This ratio
            // is 1.0 when they match (1× displays, and --hidpi on Retina).
            // The pointer is forwarded at its native macOS size — the raw
            // SkyLight backing-pixel bitmap — which matches the cursor on the
            // Mac's own screen and keeps the hotspot exact, on 1× panels,
            // Retina, and `--hidpi` alike. `--cursor-scale` (default 1.0) is a
            // pure comfort multiplier on top: some clients draw the pointer at
            // native pixels while upscaling the desktop image to their window,
            // which can make a native-size pointer look small. Clamped to a
            // sane band; the hotspot stays accurate at any value.
            // Only on the virtual-display path (`known_backing_px` is set there):
            // auto-scaling the pointer on the mirror path was tried and rejected
            // (docs/known-quirks.md, HiDPI note), so that path keeps the plain
            // user multiplier.
            let cursor_scale = if known_backing_px.is_some() {
                effective_cursor_scale(
                    (native_w, native_h),
                    (backing_w, backing_h),
                    (width, height),
                    cursor_scale_multiplier,
                )
            } else {
                cursor_scale_multiplier.clamp(0.1, 8.0)
            };
            tracing::debug!(
                native_w,
                native_h,
                backing_w,
                backing_h,
                session_w = width,
                session_h = height,
                cursor_scale,
                "cursor pointer scaling"
            );
            let cursor = CursorState::new(width, height, screen_size_pts, cursor_scale)?;
            let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));

            // Reset the cross-connection suppress flag — the `Arc<AtomicBool>`
            // is owned by the server and survives disconnect/reconnect, so a
            // value left set `true` at the previous session's teardown would
            // freeze the new session the moment the gate arms (first EGFX
            // frame ships). Fresh state per connection is the only safe
            // default; the gate then trips correctly when the new client's
            // own SuppressOutput PDU lands.
            if let Some(flag) = display_suppressed.as_ref() {
                flag.store(false, Ordering::Relaxed);
            }

            Ok(Self {
                stream,
                pending: std::collections::VecDeque::new(),
                seeded: false,
                force_full_frame,
                source_backing: (backing_w, backing_h),
                cursor,
                last_cursor_poll: None,
                gfx,
                keyframe_on_change,
                kf_armed: true,
                click_signal,
                frame_interval,
                flush_frames,
                flush_remaining: 0,
                last_frame: None,
                display_suppressed,
                was_suppressed: false,
                suppressed_since: None,
                first_egfx_frame_sent: false,
                warp_cursor_home,
                pending_resize,
                desktop_size,
                suppress_next_adopt,
                resync,
            })
        }
    }

    /// Build a `BitmapUpdate` for a sub-rectangle of the captured frame by
    /// copying the rect's pixels into a tightly-packed buffer.
    fn rect_update(
        src: &[u8],
        src_stride: usize,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    ) -> Option<DisplayUpdate> {
        let (Some(width), Some(height)) = (NonZeroU16::new(w), NonZeroU16::new(h)) else {
            return None;
        };
        let row_bytes = usize::from(w) * 4;
        let stride = NonZeroUsize::new(row_bytes)?;
        let mut data = Vec::with_capacity(row_bytes * usize::from(h));
        for row in 0..usize::from(h) {
            let src_off = (usize::from(y) + row) * src_stride + usize::from(x) * 4;
            data.extend_from_slice(&src[src_off..src_off + row_bytes]);
        }
        Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x,
            y,
            width,
            height,
            format: PixelFormat::BgrA32,
            data: Bytes::from(data),
            stride,
        }))
    }

    impl Drop for ScreenCaptureUpdates {
        fn drop(&mut self) {
            let _ = self.stream.stop_capture();
            // On a virtual-display session the cursor was last posted into the
            // virtual display's region of the global coordinate space, which is
            // off every physical panel. The virtual display outlives this
            // per-connection object (the server keeps running for the next
            // client), so without intervention the local cursor is stranded and
            // invisible after disconnect. Warp it back to the center of the
            // primary physical display so the Mac stays usable. Best-effort.
            if self.warp_cursor_home {
                use core_graphics::display::CGDisplay;
                use core_graphics::geometry::CGPoint;
                let b = CGDisplay::main().bounds();
                let center = CGPoint::new(
                    b.origin.x + b.size.width / 2.0,
                    b.origin.y + b.size.height / 2.0,
                );
                match CGDisplay::warp_mouse_cursor_position(center) {
                    Ok(()) => tracing::debug!(
                        x = center.x,
                        y = center.y,
                        "warped cursor to primary on disconnect"
                    ),
                    Err(e) => tracing::warn!(?e, "failed to warp cursor home on disconnect"),
                }
            }
        }
    }

    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for ScreenCaptureUpdates {
        async fn next_update(&mut self) -> Result<Option<DisplayUpdate>> {
            loop {
                // EXPERIMENTAL blank-recovery: if the H.264 blank detector armed
                // a bare core reactivation (BlankAction::Reactivate), emit a
                // no-op DisplayUpdate::Resize to the same size. The vendored
                // server turns that into Server Deactivate All → new Demand
                // Active while preserving the static channels, so the EGFX DVC
                // and its surface survive (no resize_with_monitors/DeleteSurface)
                // — the one untested lever for the mstsc reconnect-blank. A
                // forced IDR was already armed on the ctx.
                if let Some(gfx) = self.gfx.as_ref() {
                    // Manual A/V resync hotkey (Ctrl+Alt+Shift+R, set in
                    // input.rs through the shared ResyncSignal): force a clean IDR
                    // keyframe to repaint a stale/idle-blanked mstsc presentation.
                    // Deliberately lighter than the full core reactivation
                    // (gfx.request_reactivation), which on the headless
                    // virtual-display path cascades into a visible session
                    // re-cycle — see Gfx::force_keyframe.
                    if self.resync.take_video() {
                        gfx.force_keyframe();
                    }
                    if let Some((w, h)) = gfx.take_reactivate_request() {
                        // See `CaptureDisplay::suppress_next_adopt`: without
                        // this, the reactivation's `request_initial_size`
                        // call could re-adopt whatever size the client's
                        // Confirm Active happens to echo, undoing this
                        // same-size reactivate. Same-size made the bug
                        // invisible here (see the pending_resize case below,
                        // where it was caught live), but the exposure is
                        // identical — set it unconditionally for safety.
                        self.suppress_next_adopt.store(true, Ordering::Relaxed);
                        return Ok(Some(DisplayUpdate::Resize(DesktopSize {
                            width: w,
                            height: h,
                        })));
                    }
                }

                // Client-driven live resize (window drag), debounced. Both
                // codec paths ride the SAME core deactivation-reactivation
                // (the vendored server's `DisplayUpdate::Resize` machinery):
                // after the reactivation, `client_loop` re-runs `updates()` and
                // a fresh `ScreenCaptureUpdates` is built at the new size, so
                // capture-side state rebuilds exactly like a fresh connect.
                //
                // The EGFX difference is one extra step: reset the per-
                // connection surface/encoder state FIRST (`reset_for_live_
                // resize`), so the first post-reactivation frame re-runs
                // `setup_locked` from scratch — RESET_GRAPHICS at the new
                // size, fresh surface, fresh VideoToolbox encoder, IDR —
                // exactly the sequence a brand-new connection gets, and the
                // resize response MS-RDPEDISP expects (deactivation-
                // reactivation + graphics reset, what real RDS servers send).
                // A channel-level surface swap withOUT the core reactivation
                // was tried first and was visually broken (blinking) on
                // Windows App for macOS despite clean wire mechanics.
                //
                // Write the new size into the shared `desktop_size` before
                // emitting (so input scaling sees it immediately) and arm
                // `suppress_next_adopt` — LIVE-VERIFIED 2026-07-09 against
                // Windows App for macOS that without it, the reactivation's
                // `request_initial_size` call re-adopts a DIFFERENT size from
                // the client's Confirm Active bitmap capset (its original
                // connect-time size, not the size we just told it via Demand
                // Active, and not the size it just told us via the
                // MonitorLayout PDU) — silently snapping the resize back
                // before the next frame ships.
                if let Some((w, h)) = self.pending_resize.take_settled(RESIZE_DEBOUNCE) {
                    self.desktop_size.set(w, h);
                    self.suppress_next_adopt.store(true, Ordering::Relaxed);
                    if let Some(gfx) = self.gfx.as_ref() {
                        gfx.reset_for_live_resize();
                    }
                    tracing::info!(w, h, "applying debounced client-driven resize");
                    return Ok(Some(DisplayUpdate::Resize(DesktopSize {
                        width: w,
                        height: h,
                    })));
                }

                // Poll cursor at loop top — preempts queued bitmap rects so
                // pointer shape updates keep up instead of batching behind the
                // bitmap drain of the previous SCK sample. Throttled to
                // ~15 Hz: each poll is a synchronous WindowServer IPC on the
                // capture/encode critical path, and 60 Hz buys nothing over
                // 15 Hz for shape changes (see the `last_cursor_poll` field
                // note — time-based, so animated cursors keep animating).
                const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(66);
                let poll_due = self
                    .last_cursor_poll
                    .is_none_or(|t| t.elapsed() >= CURSOR_POLL_INTERVAL);
                if poll_due {
                    self.last_cursor_poll = Some(Instant::now());
                    let mut cursor_updates = self.cursor.poll();
                    if !cursor_updates.is_empty() {
                        let first = cursor_updates.remove(0);
                        for u in cursor_updates.into_iter().rev() {
                            self.pending.push_front(u);
                        }
                        return Ok(Some(first));
                    }
                }

                if let Some(update) = self.pending.pop_front() {
                    return Ok(Some(update));
                }

                // Client minimized (sent `SuppressOutput { desktop_rect: None }`)
                // — stop pulling SCK samples and stop encoding/shipping. Without
                // this, mstsc accumulates EGFX frames during a long minimize and
                // the refocus chew-through locks up its input dispatch for
                // seconds (typing/clicks queue behind decode-and-paint of every
                // buffered frame). Also tear down any in-flight flush burst —
                // re-submitting stale frames during a minimize is pointless.
                // Cursor + pending bitmap branches above still flow (they're
                // tiny and harmless to buffer at the client). Re-check the flag
                // every ~100 ms so resume is responsive.
                //
                // **Only honor suppress after the first EGFX frame has shipped.**
                // mstsc's normal connect handshake includes a
                // `SuppressOutput { None }` *before* its display surface is
                // ready; blocking the first frame leaves it with a half-init'd
                // surface that doesn't recover when we un-suppress (mstsc
                // freezes on the connection). FreeRDP doesn't issue suppress
                // during connect, so it was never affected. Gate the gate on
                // `first_egfx_frame_sent` so the handshake completes normally.
                //
                // **Debounce so transient flaps don't oscillate the pipeline.**
                // Under heavy local CPU/IO (cargo build) mstsc backs off
                // briefly when the encoded backlog grows, sending a quick
                // `SuppressOutput { None }` → `RefreshRectangle` pair (tens of
                // ms). Reacting to those rapid flaps stops/starts the video
                // pipeline and toggles the audio mute, both audible as
                // stutter. Track "first observed suppress" locally and only
                // engage the gate once the flag has been steady-`true` for
                // `SUPPRESS_DEBOUNCE`. Real multi-second minimizes still trip
                // normally.
                if self.first_egfx_frame_sent {
                    if let Some(flag) = self.display_suppressed.as_ref() {
                        if flag.load(Ordering::Relaxed) {
                            let started = *self.suppressed_since.get_or_insert_with(Instant::now);
                            if started.elapsed() >= SUPPRESS_DEBOUNCE {
                                self.was_suppressed = true;
                                self.flush_remaining = 0;
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                continue;
                            }
                        } else {
                            self.suppressed_since = None;
                        }
                    }
                }

                // While a flush burst OR a debounced resize is pending, don't
                // block indefinitely on SCK: it stops delivering frames on a
                // static screen, so wait at most one frame interval before
                // looping back to the top (where the flush burst re-submits the
                // last frame, and a settled resize gets picked up promptly
                // instead of stalling until the next real desktop change).
                // (Neither pending — the common idle case — blocks normally.)
                let refine_pending = self.flush_remaining == 0
                    && self.gfx.as_ref().is_some_and(|g| g.refine_pending());
                let sample = if self.flush_remaining > 0
                    || self.pending_resize.has_pending()
                    || refine_pending
                {
                    match tokio::time::timeout(self.frame_interval, self.stream.next()).await {
                        Ok(Some(sample)) => sample,
                        Ok(None) => return Ok(None),
                        Err(_) => {
                            let flush = self.flush_remaining > 0;
                            if flush {
                                self.flush_remaining -= 1;
                            }
                            let refine = !flush && refine_pending;
                            if let (Some(gfx), Some(pb)) =
                                (self.gfx.as_ref(), self.last_frame.as_ref())
                            {
                                if flush || refine {
                                    match pb.lock(CVPixelBufferLockFlags::READ_ONLY) {
                                        Ok(g) => {
                                            let (bgra, stride) = (g.as_slice(), g.bytes_per_row());
                                            let r = if flush {
                                                gfx.submit_bgra_regions(
                                                    bgra,
                                                    stride,
                                                    false,
                                                    crate::h264::FrameRegions::SameAsLast,
                                                    Some(pb.as_ptr().cast_const()),
                                                )
                                                .map(|_| ())
                                            } else {
                                                gfx.refine_tick(bgra, stride, false)
                                            };
                                            if let Err(e) = r {
                                                tracing::warn!(error = ?e, flush, "EGFX idle submit failed");
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                status = e,
                                                "locking the last frame failed"
                                            )
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                    }
                } else {
                    match self.stream.next().await {
                        Some(sample) => sample,
                        None => return Ok(None),
                    }
                };

                // Skip non-renderable frames (Idle, Blank, Suspended, Stopped).
                if let Some(status) = sample.frame_status() {
                    if !status.has_content() {
                        continue;
                    }
                }

                let Some(pixel_buffer) = sample.image_buffer() else {
                    continue;
                };

                let guard = pixel_buffer
                    .lock(CVPixelBufferLockFlags::READ_ONLY)
                    .map_err(|e| anyhow!("CVPixelBuffer::lock OSStatus {e}"))?;

                let pb_width = u16::try_from(guard.width()).context("pixel buffer width > u16")?;
                let pb_height =
                    u16::try_from(guard.height()).context("pixel buffer height > u16")?;
                let stride_bytes = guard.bytes_per_row();
                let src = guard.as_slice();

                // Log the dimensions SCK actually delivers, once per session.
                // `pb_width`/`pb_height` are the real captured buffer size — at
                // backing (Retina) pixels with `--hidpi`, at logical points
                // otherwise. Confirms `--hidpi` took effect and that SCK didn't
                // silently downscale.
                if !self.seeded {
                    tracing::debug!(
                        pb_width,
                        pb_height,
                        stride_bytes,
                        force_full_frame = self.force_full_frame,
                        "capture: first frame delivered"
                    );
                }

                // EGFX/H.264 path: submit the full frame to the encoder. Once
                // EGFX has negotiated (`Ok(true)`), it owns the display — skip
                // the legacy BitmapUpdate emission entirely (cursor still flows
                // via the poll at the top of the loop). Before negotiation, or
                // for non-EGFX clients (`Ok(false)`), fall through to legacy.
                if let Some(gfx) = self.gfx.as_ref() {
                    // On-demand keyframes (opt-in via --keyframe-on-change). A
                    // large change at once (window raised to front, scroll, app
                    // launch) is applied cleanly by some clients (mstsc) only on a
                    // keyframe — as a P-frame it can render garbled/stale until the
                    // next periodic IDR. Force an IDR on the rising edge of a large
                    // dirty area; small changes (typing, caret) stay below the
                    // threshold and remain cheap P-frames. (We deliberately do NOT
                    // skip unchanged frames here — mstsc only flushes its ~2-frame
                    // presentation buffer when frames keep arriving, so a continuous
                    // stream is what keeps typing/window-switching snappy at 60fps.
                    // The vImage conversion makes a steady stream cheap anyway.)
                    let kfc = self.keyframe_on_change;
                    let big_change = if kfc.enabled {
                        // Match the coordinate space SCK reports `dirty_rects()` in
                        // (source backing pixels when scaling, output buffer when 1:1).
                        let frame_px = dirty_area_denominator(
                            self.force_full_frame,
                            self.source_backing,
                            (pb_width, pb_height),
                        );
                        let changed_px: u64 = sample
                            .dirty_rects()
                            .map(|rects| {
                                rects
                                    .iter()
                                    .map(|r| {
                                        let s = r.size();
                                        (s.width.max(0.0) as u64) * (s.height.max(0.0) as u64)
                                    })
                                    .sum()
                            })
                            .unwrap_or(0);
                        // Briefly after a click, treat a much smaller change as
                        // keyframe-worthy too (a click usually precedes a UI
                        // update; the IDR still only fires if a change follows).
                        let high = if self
                            .click_signal
                            .as_ref()
                            .is_some_and(|s| s.within(kfc.click_window))
                        {
                            kfc.click_pct
                        } else {
                            kfc.change_pct
                        };
                        let low = (high / 2).max(1); // hysteresis re-arm band
                        let is_big = frame_px > 0 && changed_px * 100 >= frame_px * high;
                        let is_quiet = frame_px == 0 || changed_px * 100 < frame_px * low;
                        // Rising edge only: fire once when a large change begins,
                        // then stay quiet until it subsides below `low`. Without
                        // this, sustained churn (video, htop) above the threshold
                        // would force an IDR every frame and wreck quality.
                        if self.kf_armed && is_big {
                            self.kf_armed = false;
                            true
                        } else if is_quiet {
                            self.kf_armed = true;
                            false
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    // Force an IDR on the first frame after un-suppress: the
                    // P-frames we would have sent during the minimize depend
                    // on a reference frame mstsc may no longer hold (or its
                    // decoder state may have been torn down). Without a fresh
                    // keyframe the resume frame would decode against missing
                    // state and render garbled.
                    let resume_keyframe = if self.was_suppressed {
                        self.was_suppressed = false;
                        tracing::debug!("client un-suppress edge — forcing IDR on next encode");
                        // If EGFX is on the reliable UDP tunnel, mstsc's surface
                        // won't survive the minimize/restore — switch back to TCP
                        // BEFORE shipping the restore frame into the now-stale
                        // tunnel (no-op on TCP/lossy/default; see
                        // `Gfx::demigrate_on_resume`).
                        gfx.demigrate_on_resume();
                        true
                    } else {
                        false
                    };
                    // Only the changed rects repaint the client surface, so
                    // lossless refinement elsewhere survives (spec §8.3).
                    let regions = if !self.seeded || self.force_full_frame {
                        crate::h264::FrameRegions::Full
                    } else {
                        match sample.dirty_rects() {
                            Some(list) => crate::h264::FrameRegions::Rects(
                                list.iter()
                                    .filter_map(|r| {
                                        let (o, s) = (r.origin(), r.size());
                                        let x = o.x.max(0.0).floor() as u32;
                                        let y = o.y.max(0.0).floor() as u32;
                                        let w = (o.x + s.width).max(0.0).ceil() as u32;
                                        let h = (o.y + s.height).max(0.0).ceil() as u32;
                                        (w > x && h > y).then(|| crate::refine::Rect {
                                            x,
                                            y,
                                            w: w - x,
                                            h: h - y,
                                        })
                                    })
                                    .collect(),
                            ),
                            None => crate::h264::FrameRegions::Full,
                        }
                    };
                    let submitted = gfx.submit_bgra_regions(
                        src,
                        stride_bytes,
                        big_change || resume_keyframe,
                        regions,
                        Some(pixel_buffer.as_ptr().cast_const()),
                    );
                    // Refine static tiles even while something animates (review I4).
                    if matches!(submitted, Ok(true)) && gfx.refine_pending() {
                        if let Err(e) = gfx.refine_tick(src, stride_bytes, true) {
                            tracing::warn!(error = ?e, "lossless refinement failed");
                        }
                    }
                    match submitted {
                        Ok(true) => {
                            self.seeded = true;
                            // First-EGFX-frame milestone: arms the suppress
                            // gate (see `first_egfx_frame_sent` in the struct).
                            if !self.first_egfx_frame_sent {
                                self.first_egfx_frame_sent = true;
                                tracing::debug!(
                                    "first EGFX frame shipped — suppress gate now armed"
                                );
                            }
                            // Stash this frame and arm the flush burst so that,
                            // once SCK goes idle after this change, we re-submit
                            // it enough times to drain mstsc's presentation
                            // buffer. Reuse the buffer to avoid a per-frame
                            // realloc; clear keeps the capacity.
                            self.last_frame = Some(pixel_buffer.clone());
                            self.flush_remaining = self.flush_frames;
                            continue;
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!(error = ?e, "EGFX submit_bgra failed"),
                    }
                }

                // Decide the rect set to emit. On the first frame we always
                // send the full frame so the client's bitmap cache is seeded.
                // After that, SCK's dirty_rects tells us what changed; if the
                // attachment is missing (older macOS, no key), fall back to
                // the full frame.
                let dirty = if !self.seeded || self.force_full_frame {
                    None
                } else {
                    sample.dirty_rects()
                };

                let rects: Vec<(u16, u16, u16, u16)> = match dirty {
                    Some(list) if !list.is_empty() => list
                        .into_iter()
                        .filter_map(|r| {
                            let origin = r.origin();
                            let size = r.size();
                            let x = origin.x.max(0.0).round() as u32;
                            let y = origin.y.max(0.0).round() as u32;
                            let w = size.width.max(0.0).round() as u32;
                            let h = size.height.max(0.0).round() as u32;
                            let x = u16::try_from(x.min(u32::from(pb_width))).ok()?;
                            let y = u16::try_from(y.min(u32::from(pb_height))).ok()?;
                            let w =
                                u16::try_from(w.min(u32::from(pb_width.saturating_sub(x)))).ok()?;
                            let h = u16::try_from(h.min(u32::from(pb_height.saturating_sub(y))))
                                .ok()?;
                            if w == 0 || h == 0 {
                                None
                            } else {
                                Some((x, y, w, h))
                            }
                        })
                        .collect(),
                    _ => vec![(0, 0, pb_width, pb_height)],
                };

                // Split oversized rects into strips so each BitmapUpdate stays
                // within the size mstsc will render (see split_strips). No-op
                // for already-small rects.
                for (x, y, w, h) in rects {
                    for (sx, sy, sw, sh) in split_strips(x, y, w, h) {
                        if let Some(update) = rect_update(src, stride_bytes, sx, sy, sw, sh) {
                            self.pending.push_back(update);
                        }
                    }
                }
                self.seeded = true;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use super::*;
    use anyhow::Context;
    use std::collections::VecDeque;

    pub struct StubUpdates {
        queue: VecDeque<DisplayUpdate>,
        /// When true, `next_update` returns `Ok(None)` once `queue` drains
        /// (ends the stream) instead of parking forever. Only the test
        /// constructor sets this; production `new` keeps the park-forever
        /// behavior so a real non-macOS build's update loop neither spins
        /// nor exits after the single seed frame.
        end_on_drain: bool,
    }

    impl StubUpdates {
        pub fn new(width: u16, height: u16) -> Result<Self> {
            let w = NonZeroU16::new(width).context("width must be > 0")?;
            let h = NonZeroU16::new(height).context("height must be > 0")?;
            let stride = NonZeroUsize::new(usize::from(width) * 4).context("stride must be > 0")?;
            let pixel_count = usize::from(width) * usize::from(height);
            let mut data = Vec::with_capacity(pixel_count * 4);
            for _ in 0..pixel_count {
                data.extend_from_slice(&[0xFF, 0x10, 0x80, 0x90]);
            }
            let mut queue = VecDeque::new();
            queue.push_back(DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: w,
                height: h,
                format: PixelFormat::ARgb32,
                data: Bytes::from(data),
                stride,
            }));
            Ok(Self {
                queue,
                end_on_drain: false,
            })
        }

        /// Test-only: drive an explicit sequence of updates through the
        /// `RdpServerDisplayUpdates` trait, then end the stream. Lets the
        /// protocol-layer tests assert the update plumbing without a real
        /// ScreenCaptureKit backend.
        #[cfg(test)]
        pub fn with_updates(updates: impl IntoIterator<Item = DisplayUpdate>) -> Self {
            Self {
                queue: updates.into_iter().collect(),
                end_on_drain: true,
            }
        }
    }

    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for StubUpdates {
        async fn next_update(&mut self) -> Result<Option<DisplayUpdate>> {
            if let Some(u) = self.queue.pop_front() {
                return Ok(Some(u));
            }
            if self.end_on_drain {
                return Ok(None);
            }
            std::future::pending::<()>().await;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_desktop_size_roundtrips() {
        let size = SharedDesktopSize::new(1512, 982);
        assert_eq!(size.get(), (1512, 982));
        size.set(1920, 1080);
        assert_eq!(size.get(), (1920, 1080));
        // Clones observe the same cell — that's the whole point.
        let clone = size.clone();
        clone.set(u16::MAX, 1);
        assert_eq!(size.get(), (u16::MAX, 1));
    }

    #[test]
    fn pending_resize_starts_empty() {
        let pr = PendingResize::new();
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    #[test]
    fn pending_resize_settles_once_debounce_elapses() {
        // `take_settled` takes the debounce as a parameter, so timing can be
        // tested deterministically without sleeping: a huge debounce never
        // elapses, a zero debounce elapses immediately.
        let pr = PendingResize::new();
        pr.request(1920, 1080);
        assert!(pr.has_pending());
        assert_eq!(pr.take_settled(Duration::from_secs(3600)), None);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((1920, 1080)));
        // Consumed — nothing left to take, even at zero debounce.
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    #[test]
    fn pending_resize_later_request_supersedes_earlier() {
        // A drag emits several layout PDUs; only the last size should apply.
        let pr = PendingResize::new();
        pr.request(1024, 768);
        pr.request(1920, 1080);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((1920, 1080)));
    }

    #[test]
    fn pending_resize_clear_discards_stale_request() {
        let pr = PendingResize::new();
        pr.request(1920, 1080);
        assert!(pr.has_pending());
        pr.clear();
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    #[test]
    fn sync_superseded_detects_generation_mismatch() {
        assert!(!sync_superseded(1, 1));
        assert!(sync_superseded(1, 2));
        assert!(sync_superseded(2, 1));
        assert!(sync_superseded(0, 1));
    }

    #[test]
    fn should_block_for_swap_skips_blocking_when_live_matches_and_pending_is_stale() {
        assert!(!should_block_for_swap(false, false, true));
        assert!(!should_block_for_swap(false, true, true));
        assert!(should_block_for_swap(true, false, false));
        assert!(should_block_for_swap(true, false, true));
        assert!(should_block_for_swap(true, true, true));
        assert!(!should_block_for_swap(true, true, false));
    }

    #[test]
    fn should_discard_pending_swap_only_when_live_satisfies_and_pending_mismatches() {
        assert!(should_discard_pending_swap(true, false));
        assert!(!should_discard_pending_swap(true, true));
        assert!(!should_discard_pending_swap(false, false));
        assert!(!should_discard_pending_swap(false, true));
    }

    #[test]
    fn fallback_size_on_sync_err_prefers_plan_then_even_backing_then_requested() {
        let plan = crate::negotiator::display::plan_display(
            crate::negotiator::display::ClientMonitor {
                width_px: 3436,
                height_px: 2670,
                desktop_scale_pct: 200,
            },
        );
        // Applied plan wins over backing pixels and requested size.
        assert_eq!(
            fallback_size_on_sync_err(Some(&plan), Some((1718, 1335)), (1194, 868)),
            (3436, 2670)
        );
        // Without an applied plan, use known backing pixels rounded down to even.
        assert_eq!(
            fallback_size_on_sync_err(None, Some((1718, 1335)), (1194, 868)),
            (1718, 1334)
        );
        assert_eq!(
            fallback_size_on_sync_err(None, Some((3436, 2670)), (1194, 868)),
            (3436, 2670)
        );
        // Nothing known -> keep requested size.
        assert_eq!(
            fallback_size_on_sync_err(None, None, (1194, 868)),
            (1194, 868)
        );
    }

    #[test]
    fn resolve_backing_pixels_falls_back_to_known_mode_before_native() {
        // CGDisplayCopyDisplayMode NULL on a swapped Retina display: use helper-reported backing.
        let backing = resolve_backing_pixels(None, Some((3436, 2670)), (1718, 1335));
        assert_eq!(backing, (3436, 2670));
        // With backing resolved, 1:1 Retina capture is not misclassified as scaled.
        assert_eq!(
            capture_scaling_mode((1718, 1335), backing, (3436, 2670), true, false),
            (false, false)
        );
        // Live CG mode takes priority when present.
        assert_eq!(
            resolve_backing_pixels(Some((3840, 2160)), Some((3436, 2670)), (1920, 1080)),
            (3840, 2160)
        );
        // Neither known -> native points.
        assert_eq!(
            resolve_backing_pixels(None, None, (1718, 1335)),
            (1718, 1335)
        );
    }

    #[test]
    fn effective_cursor_scale_upscales_on_one_x_fallback_only() {
        // 1× point-size fallback for 200% client: scale cursor by 2.0 on top of user multiplier.
        assert_eq!(
            effective_cursor_scale((1718, 1335), (1718, 1335), (3436, 2670), 1.0),
            2.0
        );
        assert_eq!(
            effective_cursor_scale((1718, 1335), (1718, 1335), (3436, 2670), 1.5),
            3.0
        );
        // 1× point-size fallback for 150% client.
        assert_eq!(
            effective_cursor_scale((2560, 1440), (2560, 1440), (3840, 2160), 1.0),
            1.5
        );
        // True Retina 1:1: SkyLight already returns 2× cursor -> keep user multiplier.
        assert_eq!(
            effective_cursor_scale((1718, 1335), (3436, 2670), (3436, 2670), 1.0),
            1.0
        );
        // Retina mirror at logical points: keep user multiplier.
        assert_eq!(
            effective_cursor_scale((1512, 982), (3024, 1964), (1512, 982), 1.0),
            1.0
        );
        // 1× downscaled: never shrink below user multiplier.
        assert_eq!(
            effective_cursor_scale((1920, 1080), (1920, 1080), (1280, 720), 1.0),
            1.0
        );
    }

    #[test]
    fn dirty_area_denominator_matches_sck_dirty_rect_space() {
        // Scaling (1× fallback 1718×1335 upscaled to 3436×2670): dirty rects are in 1718×1335.
        assert_eq!(
            dirty_area_denominator(true, (1718, 1335), (3436, 2670)),
            1718 * 1335
        );
        // 1:1 capture: dirty rects are in output buffer space.
        assert_eq!(
            dirty_area_denominator(false, (3436, 2670), (3436, 2670)),
            3436 * 2670
        );
        assert_eq!(
            dirty_area_denominator(false, (3024, 1964), (1512, 982)),
            1512 * 982
        );
    }

    #[test]
    fn split_strips_passes_small_rects_through() {
        // A rect already within the limit is returned unchanged (single strip).
        assert_eq!(split_strips(0, 0, 1280, 720), vec![(0, 0, 1280, 720)]);
        assert_eq!(split_strips(10, 20, 640, 480), vec![(10, 20, 640, 480)]);
        // Zero-area rects produce nothing.
        assert_eq!(split_strips(0, 0, 0, 100), Vec::new());
        assert_eq!(split_strips(0, 0, 100, 0), Vec::new());
    }

    #[test]
    fn split_strips_breaks_tall_rects_into_strips() {
        // 1920×1080 (≈2.1 MP) exceeds the 1280×720 cap and must be split.
        let strips = split_strips(0, 0, 1920, 1080);
        assert!(strips.len() > 1, "oversized rect should split: {strips:?}");
        // Each strip is within the per-update pixel budget.
        for &(_, _, w, h) in &strips {
            assert!(u32::from(w) * u32::from(h) <= MAX_BITMAP_UPDATE_PIXELS);
            assert_eq!(w, 1920, "width is preserved; only rows are split");
        }
        // Strips tile the original rect contiguously with no gaps/overlap and
        // cover the full height.
        assert_eq!(strips.first().unwrap().1, 0);
        let mut next_y = 0u16;
        for &(x, y, _, h) in &strips {
            assert_eq!(x, 0);
            assert_eq!(y, next_y);
            next_y += h;
        }
        assert_eq!(next_y, 1080, "strips cover the whole height");
    }

    #[test]
    fn adopt_client_size_adopts_in_band_change_when_auto() {
        // Auto-size on, a different in-band size → adopt it.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            Some(DesktopSize {
                width: 1920,
                height: 1080
            })
        );
    }

    #[test]
    fn adopt_client_size_rounds_odd_sizes_down_to_even() {
        let odd = DesktopSize {
            width: 865,
            height: 1335,
        };
        assert_eq!(
            adopt_client_size(true, (1920, 1080), odd),
            Some(DesktopSize {
                width: 864,
                height: 1334
            })
        );
        // Once served at the even size, the client's odd echo is not a change.
        assert_eq!(adopt_client_size(true, (864, 1334), odd), None);
    }

    #[test]
    fn adopt_client_size_refuses_when_disabled_or_unchanged_or_out_of_band() {
        // auto_size off → never adopt.
        assert_eq!(
            adopt_client_size(
                false,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            None
        );
        // No-op echo (already current) → no change.
        assert_eq!(
            adopt_client_size(
                true,
                (1920, 1080),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            None
        );
        // Below the 200..=8192 protocol band → refuse.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 199,
                    height: 1080
                }
            ),
            None
        );
        // Above the band → refuse.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 8193
                }
            ),
            None
        );
        // Band edges are inclusive and adoptable.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 200,
                    height: 8192
                }
            ),
            Some(DesktopSize {
                width: 200,
                height: 8192
            })
        );
    }

    #[test]
    fn capture_scaling_mode_native_or_backing_is_one_to_one() {
        let native = (1512, 982);
        let backing = (3024, 1964); // Retina backing pixels
                                    // Configured == native points: 1:1, no full frame, no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1512, 982), true, false),
            (false, false)
        );
        // Configured == backing pixels (--hidpi): also 1:1, no full frame, no
        // letterbox — the HiDPI exemption that must NOT force full frames.
        assert_eq!(
            capture_scaling_mode(native, backing, (3024, 1964), true, false),
            (false, false)
        );
    }

    #[test]
    fn capture_scaling_mode_letterboxes_when_scaling_on_auto_size() {
        let native = (1512, 982);
        let backing = (3024, 1964);
        // Auto-size to a non-native size (scaling), no --stretch → letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), true, false),
            (true, true)
        );
        // --stretch opts back into fill: full frames, but no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), true, true),
            (true, false)
        );
        // Explicit --width/--height (auto_size = false): full frames (SCK scales)
        // but the picture fills (stretch), so no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), false, false),
            (true, false)
        );
    }

    // The programmable stub only exists on non-macOS builds (the Linux CI
    // target); it backs the protocol-layer trait tests below.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn stub_updates_yields_injected_sequence_then_ends() {
        use stub::StubUpdates;

        let mk = |w: u16| {
            DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: NonZeroU16::new(w).unwrap(),
                height: NonZeroU16::new(1).unwrap(),
                format: PixelFormat::ARgb32,
                data: Bytes::from(vec![0u8; usize::from(w) * 4]),
                stride: NonZeroUsize::new(usize::from(w) * 4).unwrap(),
            })
        };

        let mut updates: Box<dyn RdpServerDisplayUpdates + Send> =
            Box::new(StubUpdates::with_updates([mk(10), mk(20), mk(30)]));

        // Driven through the trait, the injected updates come back in order...
        for expected_w in [10u16, 20, 30] {
            match updates.next_update().await.unwrap() {
                Some(DisplayUpdate::Bitmap(b)) => assert_eq!(b.width.get(), expected_w),
                other => panic!("expected bitmap width {expected_w}, got {other:?}"),
            }
        }
        // ...and then the stream ends (the test constructor sets end_on_drain).
        assert!(updates.next_update().await.unwrap().is_none());
    }
}
