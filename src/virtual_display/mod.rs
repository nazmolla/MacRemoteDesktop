//! Headless virtual display backed by a private `CGVirtualDisplay`
//! handle. The Mac treats it like an attached external monitor — same
//! displayID, same SCK enumeration, same bounds in the global coord
//! space — without changing the user's primary display.
//!
//! Public API is intentionally tiny and stable: `VirtualDisplay::new`
//! gives you a handle, and `display_id`/`origin_pts`/`size_pts` are the
//! three things capture / input / cursor need to address it. Everything
//! private API-related is in `private_api.rs`; nothing outside this
//! module should touch that file.

#[cfg(target_os = "macos")]
mod private_api;

#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod host_proto;

/// The virtual display mode actually in effect after [`VirtualDisplay::apply_plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedMode {
    pub points_w: u32,
    pub points_h: u32,
    pub pixels_w: u32,
    pub pixels_h: u32,
    /// The Retina switch failed and the display was set to 1× at client pixels.
    pub fell_back_to_one_x: bool,
}

/// What happened to a background replacement display when a session asked
/// for it (see `VirtualDisplay::complete_pending_swap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapOutcome {
    /// The replacement is now the session's display.
    Swapped,
    /// It was built for a mode the session no longer wants (a client
    /// reconnected at another size while it was being built); it was
    /// discarded and the current display stays.
    Stale,
    /// Marked unwanted while still building; its own builder thread
    /// dropped it without waking the session.
    Discarded,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const DISCARDED_SWAP_ERR: &str = "background display no longer wanted";

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn is_discarded_swap_error(err: &anyhow::Error) -> bool {
    err.to_string() == DISCARDED_SWAP_ERR
}

/// The mode a hosted display is asked for under `plan`, as
/// `(pixels_w, pixels_h, scale)`: the Retina twin when `retina`, else 1× at
/// the client's pixel size.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn hosted_target(
    plan: &crate::negotiator::display::DisplayPlan,
    retina: bool,
) -> (u32, u32, u32) {
    if retina {
        (plan.points_w * 2, plan.points_h * 2, 2)
    } else {
        (plan.capture_w, plan.capture_h, 1)
    }
}

/// Whether a background build made for `built_for` may become the display of
/// a session whose plan accepts any of `wanted` (its target and its 1×
/// fallback). With no target known (no negotiated plan) the build is taken as
/// before.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn swap_still_wanted(built_for: (u32, u32, u32), wanted: Option<&[(u32, u32, u32)]>) -> bool {
    wanted.is_none_or(|w| w.contains(&built_for))
}

/// The mode to settle for when `plan`'s target can't be reached. When the
/// Retina twin was wanted, that is 1× at the plan's POINT size, upscaled on
/// capture: the UI keeps its size and is only softer. 1× at the client's pixel
/// size (the old fallback) halves the size of everything on a 200% client —
/// the "everything is too small" reports. Without Retina it is the target.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn fallback_target(
    plan: &crate::negotiator::display::DisplayPlan,
    retina: bool,
) -> (u32, u32, u32) {
    if retina {
        (plan.points_w, plan.points_h, 1)
    } else {
        hosted_target(plan, false)
    }
}

/// The modes that satisfy `plan` on a hosted display: the target and its
/// fallback (the same when the target is 1×).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn acceptable_modes(
    plan: &crate::negotiator::display::DisplayPlan,
    retina: bool,
) -> [(u32, u32, u32); 2] {
    [hosted_target(plan, retina), fallback_target(plan, retina)]
}

/// Whether a display's current mode, `(points_w, points_h, pixels_w,
/// pixels_h)`, already is `want` = `(pixels_w, pixels_h, scale)`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn mode_matches(current: (u32, u32, u32, u32), want: (u32, u32, u32)) -> bool {
    let (pw, ph, scale) = want;
    scale != 0 && current == (pw / scale, ph / scale, pw, ph)
}

/// Convert a reported `(points_w, points_h, pixels_w, pixels_h)` mode into the
/// `(pixels_w, pixels_h, scale)` tuple used by `acceptable_modes` /
/// `swap_still_wanted`. Returns `None` if dimensions are zero or inconsistent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn mode_to_target(
    points_w: u32,
    points_h: u32,
    pixels_w: u32,
    pixels_h: u32,
) -> Option<(u32, u32, u32)> {
    if points_w == 0 || points_h == 0 {
        return None;
    }
    let scale = pixels_w / points_w;
    if scale == 0 || points_w.checked_mul(scale) != Some(pixels_w) || points_h.checked_mul(scale) != Some(pixels_h) {
        return None;
    }
    Some((pixels_w, pixels_h, scale))
}

/// Format a display serial from `pid` and a non-zero 12-bit sequence counter.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn format_display_serial(pid: u32, n: u32) -> u32 {
    let seq = n & 0xFFF;
    let seq = if seq == 0 { 1 } else { seq };
    ((pid & 0xFFFFF) << 12) | seq
}

/// Allocate a helper display serial never used before in this process.
/// WindowServer caches mode lists per vendor/product/serial, so reusing a
/// serial inherits a stale mode list and can also collide a discarded
/// background build with a new one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn next_display_serial() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed) & 0xFFF;
        if n != 0 {
            return format_display_serial(std::process::id(), n);
        }
    }
}

/// Prune retiring display entries that have left `online` or are older than
/// `max_age`, returning the display ids that are still online and must be
/// waited on before creating the next virtual display.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn prune_retiring(
    entries: &mut Vec<(u32, std::time::Instant)>,
    online: &[u32],
    now: std::time::Instant,
    max_age: std::time::Duration,
) -> Vec<u32> {
    entries.retain(|&(id, registered_at)| {
        now.saturating_duration_since(registered_at) <= max_age && online.contains(&id)
    });
    entries.iter().map(|&(id, _)| id).collect()
}

/// The display the session is on, shared by everything that addresses it
/// (capture, input, audio, overlays). Fixed for a connection's lifetime; a
/// replaced virtual display publishes its new id here between connections.
/// `None` means "no specific display" (mirror-primary).
#[derive(Debug, Clone, Default)]
pub struct DisplayIdCell(std::sync::Arc<std::sync::atomic::AtomicU32>);

impl DisplayIdCell {
    pub fn new(id: Option<u32>) -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicU32::new(
            id.unwrap_or(0),
        )))
    }

    /// Current display id; 0 is never a valid CGDirectDisplayID.
    pub fn get(&self) -> Option<u32> {
        match self.0.load(std::sync::atomic::Ordering::Acquire) {
            0 => None,
            id => Some(id),
        }
    }

    #[allow(dead_code, reason = "used once a virtual display can be replaced")]
    pub fn set(&self, id: u32) {
        self.0.store(id, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "macos")]
pub use macos::{
    online_display_facts, screen_is_locked, session_is_on_console, shield_keeps_physical_main,
    take_detach_reenable_failed, virtual_display_available, CapturedPrimary, DetachedPrimary,
    PrimaryOverride, ShieldedPrimary, VirtualDisplay,
};

#[cfg(not(target_os = "macos"))]
pub use stub::{
    online_display_facts, screen_is_locked, session_is_on_console, take_detach_reenable_failed,
    virtual_display_available, CapturedPrimary, DetachedPrimary, PrimaryOverride, ShieldedPrimary,
    VirtualDisplay,
};

#[cfg(target_os = "macos")]
mod macos {
    use std::time::Duration;

    use crate::sync_ext::LockExt;
    use anyhow::{anyhow, Context, Result};
    use core_graphics::display::{
        CGConfigureOption, CGDirectDisplayID, CGDisplay, CGDisplayCapture, CGDisplayRelease,
        CGError,
    };

    use super::private_api;

    // Brief pause between CGConfigure transactions so SkyLight has a moment
    // to propagate the previous commit before we open the next one. The
    // complete call returns as soon as the transaction is queued, not when
    // it's fully applied — back-to-back configures on the same display can
    // race and reject the second with CGError 1001.
    const TX_SETTLE: Duration = Duration::from_millis(200);

    /// Every online display with the facts the negotiator classifies on.
    pub fn online_display_facts() -> Vec<crate::negotiator::host::OnlineDisplay> {
        extern "C" {
            fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
            fn CGDisplayIsBuiltin(display: u32) -> u32;
            fn CGDisplayVendorNumber(display: u32) -> u32;
        }
        let mut ids = [0u32; 32];
        let mut count = 0u32;
        // SAFETY: `ids` has room for 32 entries, which is the capacity passed, so the returned
        // count is at most 32; `count` is a valid out-pointer.
        unsafe {
            if CGGetOnlineDisplayList(32, ids.as_mut_ptr(), &mut count) != 0 {
                return Vec::new();
            }
            ids[..count as usize]
                .iter()
                .map(|&id| crate::negotiator::host::OnlineDisplay {
                    id,
                    builtin: CGDisplayIsBuiltin(id) != 0,
                    vendor: CGDisplayVendorNumber(id),
                })
                .collect()
        }
    }

    /// Whether a virtual display can actually be *activated* in this session.
    /// Requires the private `CGVirtualDisplay` class AND that we are on the
    /// console: WindowServer refuses to activate a virtual display in a
    /// background (off-console) session, so in that case the negotiator must
    /// fall back to native-framebuffer capture + resize (see
    /// `session_is_on_console`). `None`/unknown console state is treated as
    /// "on console" so the single-session path is byte-unchanged.
    pub fn virtual_display_available() -> bool {
        if objc2::runtime::AnyClass::get("CGVirtualDisplay").is_none() {
            return false;
        }
        private_api::session_is_on_console() != Some(false)
    }

    /// Set true by `DetachedPrimary::drop` when its re-enable transaction is
    /// exhausted (the panel is left disabled). On macOS 26.x the CGS app-scoped
    /// display *disable* is not reversible in-process — only the process exiting
    /// (which closes our CGS connection) reverts it — so a disconnect that hits
    /// this leaves the built-in panel dark until macrdp restarts (#168). The
    /// overlay watcher reads-and-clears this after `drop`, and under launchd
    /// deliberately exits so KeepAlive restarts a fresh process (panel back in
    /// ~2-3 s) instead of leaving it dark indefinitely. Process-global because
    /// detach is single-instance and `Drop` can't return a value to the
    /// (guard-type-generic) watcher.
    static DETACH_REENABLE_FAILED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Read-and-clear the "detach left the physical panel stuck-disabled" flag
    /// (see [`DETACH_REENABLE_FAILED`]). Returns true at most once per failure.
    pub fn take_detach_reenable_failed() -> bool {
        DETACH_REENABLE_FAILED.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the local macOS session is currently screen-locked —
    /// `None` when the underlying private-API lookup itself failed (this
    /// is NOT the same as "not locked"; see the call sites in main.rs for
    /// why the distinction matters). Thin re-export of the quarantined
    /// private-API touch — see `private_api::screen_is_locked` for the
    /// mechanism and its maintenance/fallback notes.
    pub fn screen_is_locked() -> Option<bool> {
        private_api::screen_is_locked()
    }

    /// Whether this process's GUI session is on the physical console (vs a
    /// background Fast-User-Switching session). `None` if the lookup failed —
    /// callers treat that as "assume console". See
    /// `private_api::session_is_on_console` for the mechanism and why it gates
    /// virtual-display availability for multi-user.
    pub fn session_is_on_console() -> Option<bool> {
        private_api::session_is_on_console()
    }

    // CGGetOnlineDisplayList is a public CoreGraphics symbol but isn't in the
    // core-graphics crate. "Online" includes both active displays and any
    // online-but-currently-disabled displays — which is exactly the set we
    // need to look at when recovering from a prior install/drop that left a
    // physical display stuck disabled.
    fn online_displays() -> Result<Vec<CGDirectDisplayID>, CGError> {
        extern "C" {
            fn CGGetOnlineDisplayList(
                max_displays: u32,
                online_displays: *mut CGDirectDisplayID,
                display_count: *mut u32,
            ) -> CGError;
        }
        // SAFETY: the first call passes a null buffer with capacity 0 to get the count; the second
        // passes a buffer of exactly that many entries with that capacity, and the result is
        // truncated to the number written.
        unsafe {
            let mut count: u32 = 0;
            let r = CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count);
            if r != 0 {
                return Err(r);
            }
            let mut buf: Vec<CGDirectDisplayID> = vec![0; count as usize];
            let mut got: u32 = 0;
            let r = CGGetOnlineDisplayList(count, buf.as_mut_ptr(), &mut got);
            if r != 0 {
                return Err(r);
            }
            buf.truncate(got as usize);
            Ok(buf)
        }
    }

    use super::host::HostProcess;
    use super::host_proto::{HostMode, HostReply};

    fn wait_for_retiring_displays() {
        const POLL: Duration = Duration::from_millis(50);
        const CAP: Duration = Duration::from_secs(10);
        const MAX_AGE: Duration = Duration::from_secs(30);

        if super::host::with_retiring(|r| r.is_empty()) {
            return;
        }
        let started = std::time::Instant::now();
        let deadline = started + CAP;
        let mut waited = false;
        loop {
            // Serials of the helper ("macr") displays still online.
            let online = match online_displays() {
                Ok(list) => list
                    .into_iter()
                    .map(CGDisplay::new)
                    .filter(|d| d.vendor_number() == 0x6D61_6372)
                    .map(|d| d.serial_number())
                    .collect::<Vec<u32>>(),
                Err(e) => {
                    tracing::warn!(
                        error = e,
                        "CGGetOnlineDisplayList failed while waiting for retiring displays — proceeding"
                    );
                    return;
                }
            };
            let still_online = super::host::with_retiring(|retiring| {
                super::prune_retiring(retiring, &online, std::time::Instant::now(), MAX_AGE)
            });
            if still_online.is_empty() {
                if waited {
                    tracing::info!(
                        waited_ms = started.elapsed().as_millis() as u64,
                        "retiring virtual display(s) went offline"
                    );
                }
                return;
            }
            if std::time::Instant::now() >= deadline {
                tracing::warn!(
                    waited_ms = started.elapsed().as_millis() as u64,
                    ?still_online,
                    "timed out waiting for retiring virtual display(s) to go offline — proceeding"
                );
                return;
            }
            waited = true;
            std::thread::sleep(POLL);
        }
    }

    /// Start a helper and create its display at `pixels_w × pixels_h`, `scale`×.
    fn start_host(
        serial: u32,
        pixels_w: u32,
        pixels_h: u32,
        scale: u32,
    ) -> Result<(HostProcess, HostMode)> {
        let (proc, reply) = start_host_keep(serial, pixels_w, pixels_h, scale)?;
        match reply {
            HostReply::Ok(m) => Ok((proc, m)),
            HostReply::NeedsReplace => Err(anyhow!(
                "fresh display host could not reach {pixels_w}×{pixels_h} at {scale}×"
            )),
            HostReply::Err(e) => Err(anyhow!("display host: {e}")),
        }
    }

    /// Like [`start_host`] but hands back the helper together with its reply,
    /// so a caller can keep a host whose display exists but missed the wanted
    /// mode (and re-mode it in place instead of paying for another spawn).
    fn start_host_keep(
        serial: u32,
        pixels_w: u32,
        pixels_h: u32,
        scale: u32,
    ) -> Result<(HostProcess, HostReply)> {
        wait_for_retiring_displays();
        private_api::wait_for_change_slot();
        let started = std::time::Instant::now();
        let mut proc = HostProcess::spawn(crate::brand::NAME)?;
        proc.set_serial(serial);
        let reply = proc.command(&format!("create {serial} {pixels_w} {pixels_h} {scale}"))?;
        tracing::info!(
            took_ms = started.elapsed().as_millis() as u64,
            pixels_w,
            pixels_h,
            scale,
            "display host create finished"
        );
        Ok((proc, reply))
    }

    /// Who owns the CGVirtualDisplay: this process, or a `macrdpdisplay`
    /// helper (`MACRDP_DISPLAY_HOST=1`) that can be replaced.
    enum Backend {
        InProcess(private_api::Handle),
        Host {
            /// `None` only while a replacement is being started.
            proc: Option<super::host::HostProcess>,
            serial: u32,
        },
    }

    pub struct VirtualDisplay {
        // RAII: dropped last so the display is removed after we've
        // logged anything we want to log about it.
        _handle: Backend,
        display_id: u32,
        id_cell: super::DisplayIdCell,
        origin_pts: (f64, f64),
        size_pts: (f64, f64),
        /// Displays for a multi-monitor client's other monitors, one helper each.
        extras: Vec<(HostProcess, u32)>,
        /// A replacement host being built in the background while the session
        /// is served from the current display (see `begin_deferred_swap`).
        pending_swap: Option<PendingSwap>,
        /// Called from the background thread once the replacement is ready
        /// (or failed), so the capture loop reactivates and swaps. Read when
        /// the build finishes, not when it starts, so it reaches whichever
        /// connection is live by then.
        swap_notifier: SwapNotifierSlot,
        /// The 1x mode to settle for if the wanted Retina mode is not published.
        deferred_fallback: Option<(u32, u32, u32)>,
        /// Background builds that were no longer wanted, removed off the
        /// session's path by [`Self::release_discarded`].
        discarded: Vec<HostProcess>,
        /// The mode the helper last reported for the current display. Viga
        /// can't always read a display it did not create (2026-12-02: right
        /// after a swap, `CGDisplayCopyDisplayMode` returned nothing for the
        /// new display, which forced a slow replace-first), so this is the
        /// fallback when WindowServer won't answer.
        last_mode: Option<HostMode>,
        /// One deferred swap may start on a reactivation: set when a build was
        /// discarded as stale, so the session it left on the wrong display
        /// still gets its own. Never set otherwise, so a failed build or a live
        /// window resize can't start a chain of replacements.
        defer_on_reactivation: bool,
    }

    type SwapNotifierSlot =
        std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>>;

    struct PendingSwap {
        rx: std::sync::mpsc::Receiver<Result<(HostProcess, HostMode, u32)>>,
        /// A build received while the session that waited for it had been
        /// superseded; kept for the live connection's sync to judge.
        ready: Option<Result<(HostProcess, HostMode, u32)>>,
        serial: u32,
        /// The mode it is being built for, `(pixels_w, pixels_h, scale)`.
        want: (u32, u32, u32),
        /// A new connection is waiting for this build itself, so the
        /// background thread need not ask for a reactivation.
        claimed: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// The live display already satisfies the session and this build does
        /// not; drop the built host in its own thread without notifying.
        discard_on_finish: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl VirtualDisplay {
        /// Allocate a headless display at `width × height` pixels and
        /// `refresh_hz` Hz. Refresh rate is mostly cosmetic — the RDP
        /// server's frame cadence is independent — but a real value
        /// keeps `Displays.app` from looking weird.
        ///
        /// Returns an Err with a clear "private API unavailable" message
        /// if any of the underlying CG symbols / Obj-C classes can't be
        /// resolved on this macOS version. Caller should treat that as
        /// "this feature isn't usable here," not a fatal bug.
        pub fn new(width: u32, height: u32, refresh_hz: u32) -> Result<Self> {
            // On unless MACRDP_DISPLAY_HOST is set to a false value.
            let hosted = crate::tunables::var("MACRDP_DISPLAY_HOST").map_or(true, |v| {
                !matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            });
            if hosted {
                if super::host::helper_available() {
                    return Self::new_hosted(width, height);
                }
                tracing::warn!(
                    "macrdpdisplay helper not found — running the virtual display \
                     in-process (it cannot be replaced if it gets stuck)"
                );
            }
            let handle = private_api::create(width, height, refresh_hz, crate::brand::NAME)
                .context("creating virtual display")?;

            // CGDisplayBounds gives both the origin (in global point space)
            // and the point-space size. macOS auto-arranges new displays
            // off the right edge of the main panel by default; the origin
            // is what we add to mouse coords so CGEventPost lands events
            // on the vdisplay, not on the user's main screen.
            let id = handle.display_id();
            let bounds = CGDisplay::new(id).bounds();
            if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
                return Err(anyhow!(
                    "virtual display registered (id={id}) but CGDisplayBounds \
                     returned a zero-size rect — the system hasn't finished \
                     activating it yet"
                ));
            }

            Ok(Self {
                _handle: Backend::InProcess(handle),
                display_id: id,
                id_cell: super::DisplayIdCell::new(Some(id)),
                origin_pts: (bounds.origin.x, bounds.origin.y),
                size_pts: (bounds.size.width, bounds.size.height),
                extras: Vec::new(),
                pending_swap: None,
                swap_notifier: SwapNotifierSlot::default(),
                deferred_fallback: None,
                discarded: Vec::new(),
                last_mode: None,
                defer_on_reactivation: false,
            })
        }

        /// A 1× display at `width × height` owned by a fresh helper process.
        fn new_hosted(width: u32, height: u32) -> Result<Self> {
            let serial = super::next_display_serial();
            let (proc, mode) = start_host(serial, width, height, 1)?;
            let first_mode = mode;
            let mut vd = Self {
                _handle: Backend::Host {
                    proc: Some(proc),
                    serial,
                },
                display_id: mode.display_id,
                id_cell: super::DisplayIdCell::new(Some(mode.display_id)),
                origin_pts: (0.0, 0.0),
                size_pts: (0.0, 0.0),
                extras: Vec::new(),
                pending_swap: None,
                swap_notifier: SwapNotifierSlot::default(),
                deferred_fallback: None,
                discarded: Vec::new(),
                last_mode: None,
                defer_on_reactivation: false,
            };
            vd.last_mode = Some(first_mode);
            vd.refresh_bounds();
            Ok(vd)
        }

        /// The display's current mode, `(points_w, points_h, pixels_w,
        /// pixels_h)`: as WindowServer reports it, else as the helper last
        /// reported it for this display.
        pub fn known_mode(&self) -> Option<(u32, u32, u32, u32)> {
            private_api::current_mode(self.display_id).or_else(|| {
                self.last_mode
                    .filter(|m| m.display_id == self.display_id)
                    .map(|m| (m.points_w, m.points_h, m.pixels_w, m.pixels_h))
            })
        }

        /// Install the callback the background build calls when it finishes.
        pub fn set_swap_notifier(&mut self, notifier: std::sync::Arc<dyn Fn() + Send + Sync>) {
            *self.swap_notifier.lock_or_recover() = Some(notifier);
        }

        fn has_swap_notifier(&self) -> bool {
            self.swap_notifier.lock_or_recover().is_some()
        }

        /// A replacement host is being built; the session is on the old display.
        pub fn swap_pending(&self) -> bool {
            self.pending_swap.is_some()
        }

        /// Whether the in-flight background swap's target matches any mode in `wanted`.
        pub fn pending_swap_matches(&self, wanted: Option<&[(u32, u32, u32)]>) -> bool {
            self.pending_swap
                .as_ref()
                .is_some_and(|p| super::swap_still_wanted(p.want, wanted))
        }

        /// A newer connection wants the in-flight build after all: undo an
        /// earlier `discard_pending_swap_on_finish`.
        pub fn keep_pending_swap(&mut self) {
            if let Some(p) = self.pending_swap.as_ref() {
                p.discard_on_finish
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }

        /// Mark the in-flight background build to be dropped on its own thread
        /// once it finishes, without notifying the live session.
        pub fn discard_pending_swap_on_finish(&mut self) {
            if let Some(p) = self.pending_swap.as_ref() {
                p.discard_on_finish
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        /// The modes that satisfy `plan` on this display (its target and the
        /// 1× fallback), or `None` for an in-process display (never swapped).
        pub fn plan_modes(
            &self,
            plan: &crate::negotiator::display::DisplayPlan,
        ) -> Option<[(u32, u32, u32); 2]> {
            matches!(self._handle, Backend::Host { .. }).then(|| {
                super::acceptable_modes(plan, plan.hidpi && crate::tunables::truthy("MACRDP_RETINA_VD"))
            })
        }

        /// Whether the display is already in `want` = `(pixels_w, pixels_h,
        /// scale)`, as WindowServer reports it.
        pub fn is_in_mode(&self, want: (u32, u32, u32)) -> bool {
            self.known_mode().is_some_and(|cur| super::mode_matches(cur, want))
        }

        /// Remove discarded background displays off the session's path.
        pub fn release_discarded(&mut self) {
            for proc in self.discarded.drain(..) {
                proc.mark_retiring();
                std::thread::spawn(move || drop(proc));
            }
        }

        /// Serve the session from the current display and build the replacement
        /// in the background. Returns the mode currently in effect, or `None`
        /// when deferral is not possible (the caller then replaces in place).
        fn begin_deferred_swap(&mut self, want: (u32, u32, u32)) -> Option<HostMode> {
            let refuse = |why: &str| {
                tracing::info!(why, "deferred display swap not possible");
                None
            };
            if !self.has_swap_notifier() {
                return refuse("no H.264 session to notify");
            }
            let notifier = self.swap_notifier.clone();
            if crate::tunables::var("MACRDP_DEFERRED_SWAP").is_ok_and(|v| v.trim() == "0") {
                return refuse("disabled by MACRDP_DEFERRED_SWAP=0");
            }
            if self.pending_swap.is_some() {
                return refuse("a replacement is already being built");
            }
            if !self.extras.is_empty() {
                return refuse("multi-monitor session");
            }
            let Backend::Host { proc, serial } = &self._handle else {
                return refuse("in-process display");
            };
            if proc.is_none() {
                return refuse("no running display host");
            }
            let Some((points_w, points_h, pixels_w, pixels_h)) = self.known_mode() else {
                return refuse("current mode of the display is unreadable");
            };
            // Unique serial never used before in this process, so WindowServer
            // never reuses a stale mode list or collides with a discarded build.
            let old_serial = *serial;
            let new_serial = super::next_display_serial();
            let fallback = self.deferred_fallback;
            let (tx, rx) = std::sync::mpsc::channel();
            let claimed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_claimed = claimed.clone();
            let discard_on_finish = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_discard = discard_on_finish.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let built = (|| -> Result<(HostProcess, HostMode, u32)> {
                    let (mut proc, reply) = start_host_keep(new_serial, want.0, want.1, want.2)?;
                    let other = match reply {
                        HostReply::Ok(m) => return Ok((proc, m, new_serial)),
                        other => other,
                    };
                    let Some((fw, fh, fs)) = fallback else {
                        return Err(anyhow!("background display host: {other:?}"));
                    };
                    tracing::warn!(
                        reply = ?other,
                        "Retina mode unavailable on the background host — settling for 1×"
                    );
                    private_api::wait_for_change_slot();
                    match proc.command(&format!("mode {fw} {fh} {fs}"))? {
                        HostReply::Ok(m) => return Ok((proc, m, new_serial)),
                        // The helper can't prove a 1x mode at the point size it
                        // may still show at 2x (its own mode is unreadable). A
                        // fresh helper created at 1x can.
                        HostReply::NeedsReplace => {}
                        other => return Err(anyhow!("background 1× fallback: {other:?}")),
                    }
                    drop(proc);
                    if thread_discard.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(anyhow!(super::DISCARDED_SWAP_ERR));
                    }
                    let fresh_serial = super::next_display_serial();
                    tracing::info!(
                        fw,
                        fh,
                        "1× fallback needs a fresh display host — starting one"
                    );
                    match start_host_keep(fresh_serial, fw, fh, fs)? {
                        (fresh, HostReply::Ok(m)) => Ok((fresh, m, fresh_serial)),
                        (_, other) => Err(anyhow!("background fresh 1× host: {other:?}")),
                    }
                })();
                tracing::info!(
                    took_ms = started.elapsed().as_millis() as u64,
                    ok = built.is_ok(),
                    serial = built.as_ref().map_or(new_serial, |b| b.2),
                    "background display host finished"
                );
                if thread_discard.load(std::sync::atomic::Ordering::SeqCst) {
                    drop(built);
                    let _ = tx.send(Err(anyhow!(super::DISCARDED_SWAP_ERR)));
                    return;
                }
                if tx.send(built).is_err() {
                    // Nobody is listening any more; the helper was dropped
                    // with the unsent value (its Drop registers it retiring).
                    return;
                }
                // A new connection waiting on this build swaps it itself; a
                // reactivation would only re-run that connection's setup.
                if !thread_claimed.load(std::sync::atomic::Ordering::SeqCst) {
                    let current = notifier.lock_or_recover().clone();
                    if let Some(notify) = current {
                        notify();
                    }
                }
            });
            self.pending_swap = Some(PendingSwap {
                rx,
                ready: None,
                serial: new_serial,
                want,
                claimed,
                discard_on_finish,
            });
            tracing::info!(
                points_w,
                points_h,
                want_w = want.0,
                want_h = want.1,
                scale = want.2,
                old_serial,
                new_serial,
                "pinned display host — serving the existing display while the replacement is built"
            );
            Some(HostMode {
                display_id: self.display_id,
                points_w,
                points_h,
                pixels_w,
                pixels_h,
            })
        }

        /// Adopt the background replacement. With `block`, wait for it (a new
        /// connection must not race it). `None` = nothing pending or not
        /// ready yet; `Some(Err)` = it failed (the old display stays).
        ///
        /// `wanted` is the mode the live session needs now. A build made for
        /// another mode (the client reconnected at a different size while it
        /// was being built) is discarded rather than adopted, so the session
        /// is never served from a display sized for a previous connection.
        pub fn complete_pending_swap(
            &mut self,
            block: bool,
            wanted: Option<&[(u32, u32, u32)]>,
            superseded: &dyn Fn() -> bool,
        ) -> Option<Result<super::SwapOutcome>> {
            // Bound how long a connecting session blocks waiting for an
            // in-flight background build (holding the VirtualDisplay lock). On
            // timeout the build stays pending with `claimed = false` so the
            // session serves the interim display now and swaps once the
            // background thread finishes and notifies it.
            const SWAP_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

            let mut pending = self.pending_swap.take()?;
            let built = if let Some(ready) = pending.ready.take() {
                ready
            } else if block {
                pending
                    .claimed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                match pending.rx.recv_timeout(SWAP_WAIT_TIMEOUT) {
                    Ok(b) => b,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // Re-arm notification before checking once more so a
                        // result that arrived on the timeout edge is not lost.
                        pending
                            .claimed
                            .store(false, std::sync::atomic::Ordering::SeqCst);
                        match pending.rx.try_recv() {
                            Ok(b) => b,
                            Err(std::sync::mpsc::TryRecvError::Empty) => {
                                tracing::warn!(
                                    timeout_s = SWAP_WAIT_TIMEOUT.as_secs(),
                                    serial = pending.serial,
                                    "timed out waiting for background display host — keeping it pending"
                                );
                                self.pending_swap = Some(pending);
                                return None;
                            }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                return Some(Err(anyhow!("background display host vanished")));
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Some(Err(anyhow!("background display host vanished")));
                    }
                }
            } else {
                match pending.rx.try_recv() {
                    Ok(b) => b,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        self.pending_swap = Some(pending);
                        return None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return Some(Err(anyhow!("background display host vanished")));
                    }
                }
            };
            // The session that waited may have been replaced while it waited:
            // its `wanted` is stale. Keep the result for the live connection's
            // sync to judge instead of swapping or discarding on its behalf.
            if superseded() {
                pending.ready = Some(built);
                self.pending_swap = Some(pending);
                return None;
            }
            let (new_proc, mode, built_serial) = match built {
                Ok(v) => v,
                Err(e) if super::is_discarded_swap_error(&e) => {
                    tracing::info!(
                        serial = pending.serial,
                        "background display no longer wanted — dropped off-thread"
                    );
                    return Some(Ok(super::SwapOutcome::Discarded));
                }
                Err(e) => return Some(Err(e)),
            };
            let built_target = super::mode_to_target(
                mode.points_w,
                mode.points_h,
                mode.pixels_w,
                mode.pixels_h,
            );
            if !super::swap_still_wanted(built_target.unwrap_or(pending.want), wanted) {
                tracing::info!(
                    built_for = ?pending.want,
                    built_mode = ?built_target,
                    wanted = ?wanted,
                    "discarding a background display built for a previous session size"
                );
                // Registered now, not when release_discarded runs: a build
                // started before then must already wait for this display.
                new_proc.mark_retiring();
                self.discarded.push(new_proc);
                self.defer_on_reactivation = true;
                return Some(Ok(super::SwapOutcome::Stale));
            }
            let Backend::Host { proc, serial } = &mut self._handle else {
                return Some(Err(anyhow!("only a hosted display can be swapped")));
            };
            let old = proc.replace(new_proc);
            *serial = built_serial;
            let new_serial = *serial;
            let old_id = self.display_id;
            self.last_mode = Some(mode);
            self.display_id = mode.display_id;
            self.id_cell.set(mode.display_id);
            self.refresh_bounds();
            // The old display is no longer addressed by anything; its slow
            // removal happens off the session's path.
            if let Some(old) = old {
                old.mark_retiring();
                std::thread::spawn(move || drop(old));
            }
            tracing::info!(
                old_id,
                new_id = mode.display_id,
                serial = new_serial,
                pixels_w = mode.pixels_w,
                pixels_h = mode.pixels_h,
                "swapped to the background display host"
            );
            Some(Ok(super::SwapOutcome::Swapped))
        }

        /// Swap the helper for a fresh one at the wanted mode. The display id
        /// changes, so this is only done before a connection starts using it.
        fn replace_host(&mut self, pixels_w: u32, pixels_h: u32, scale: u32) -> Result<HostMode> {
            if !matches!(self._handle, Backend::Host { .. }) {
                return Err(anyhow!("only a hosted display can be replaced"));
            }
            let new_serial = super::next_display_serial();
            let old_id = self.display_id;
            // Clear cached mode as soon as the old host is dropped so a
            // subsequent host_mode() cannot short-circuit against a dead id.
            self.last_mode = None;
            let Backend::Host { proc, serial } = &mut self._handle else {
                unreachable!();
            };
            // The old helper removes its display (under the machine-wide lock)
            // before the new one is created.
            let teardown = std::time::Instant::now();
            drop(proc.take());
            tracing::info!(
                took_ms = teardown.elapsed().as_millis() as u64,
                "previous display host removed"
            );
            let (new_proc, reply) = start_host_keep(new_serial, pixels_w, pixels_h, scale)?;
            let mode = match reply {
                HostReply::Ok(m) => m,
                other => {
                    // The display exists but did not reach the wanted mode (a
                    // Retina mode WindowServer has not published yet). Keep
                    // the helper so the caller's 1x fallback re-modes it in
                    // place; discarding it cost a second spawn + teardown.
                    let why = match other {
                        HostReply::Err(e) => format!("display host: {e}"),
                        _ => format!(
                            "fresh display host could not reach {pixels_w}×{pixels_h} at {scale}×"
                        ),
                    };
                    if !new_proc.is_broken() {
                        *proc = Some(new_proc);
                        *serial = new_serial;
                    }
                    return Err(anyhow!(why));
                }
            };
            *proc = Some(new_proc);
            *serial = new_serial;
            let live_serial = *serial;
            self.last_mode = Some(mode);
            self.display_id = mode.display_id;
            self.id_cell.set(mode.display_id);
            self.refresh_bounds();
            tracing::info!(
                old_id,
                new_id = mode.display_id,
                serial = live_serial,
                pixels_w,
                pixels_h,
                scale,
                "virtual display replaced by a fresh display host"
            );
            Ok(mode)
        }

        /// Create a display sized and scaled per a negotiated [`DisplayPlan`]
        /// (Retina twin selected when `plan.hidpi`, sRGB primaries always).
        #[allow(
            dead_code,
            reason = "phase 1 of the negotiated-session plan; wired in by a later phase"
        )]
        pub fn new_planned(plan: &crate::negotiator::display::DisplayPlan) -> Result<Self> {
            // Created at 1× at the client's pixel size, so it is right even if the
            // Retina step falls back. Not at the plan's point size: macOS will not
            // switch to Retina at the point size of the current 1× mode.
            let mut vd = Self::new(plan.capture_w, plan.capture_h, 60)?;
            vd.apply_plan(plan)?;
            Ok(vd)
        }

        /// Switch to a negotiated plan. If the Retina variant can't be made
        /// active, fall back to 1× at the client's pixel size (never a silently
        /// mis-sized display) and report it.
        pub fn apply_plan(
            &mut self,
            plan: &crate::negotiator::display::DisplayPlan,
        ) -> Result<super::AppliedMode> {
            self.apply_plan_with(plan, false)
        }

        /// [`Self::apply_plan`]; with `may_replace`, a hosted display that cannot
        /// reach the mode is replaced by a fresh host (new display id). Only pass
        /// it before a connection has started using the display.
        pub fn apply_plan_with(
            &mut self,
            plan: &crate::negotiator::display::DisplayPlan,
            may_replace: bool,
        ) -> Result<super::AppliedMode> {
            let retina_allowed = crate::tunables::truthy("MACRDP_RETINA_VD");
            if matches!(self._handle, Backend::Host { .. }) {
                return self.apply_plan_hosted(plan, plan.hidpi && retina_allowed, may_replace);
            }
            let Backend::InProcess(handle) = &self._handle else {
                unreachable!("hosted displays returned above");
            };
            // Retina is opt-in until it is reliable: a Retina request that macOS
            // lands on its 1× twin can leave the display stuck at that size, so
            // by default a high-DPI client gets 1× at its exact pixel size.
            let first = if plan.hidpi && !retina_allowed {
                Err(anyhow!(
                    "Retina virtual display modes are off (MACRDP_RETINA_VD)"
                ))
            } else {
                handle.apply_points_mode(plan.points_w, plan.points_h, plan.hidpi)
            };
            let (mode, fell_back) = match first {
                Ok(m) => (m, false),
                Err(e) if plan.hidpi => {
                    tracing::warn!(
                        error = %e,
                        points_w = plan.points_w,
                        points_h = plan.points_h,
                        "Retina mode unavailable — falling back to 1× at client pixels"
                    );
                    let m = handle
                        .apply_mode_one_x_legacy(plan.capture_w, plan.capture_h)
                        .context("1× fallback mode")?;
                    (m, true)
                }
                Err(e) => return Err(e.context("applying virtual display plan")),
            };
            self.refresh_bounds();
            Ok(super::AppliedMode {
                points_w: mode.0,
                points_h: mode.1,
                pixels_w: mode.2,
                pixels_h: mode.3,
                fell_back_to_one_x: fell_back,
            })
        }

        fn apply_plan_hosted(
            &mut self,
            plan: &crate::negotiator::display::DisplayPlan,
            retina: bool,
            may_replace: bool,
        ) -> Result<super::AppliedMode> {
            let one_x = super::fallback_target(plan, retina);
            let want = super::hosted_target(plan, retina);
            self.deferred_fallback = retina.then_some(one_x);
            let (mode, fell_back) = match self.host_mode(want, may_replace) {
                Ok(m) => (m, false),
                Err(e) if retina => {
                    tracing::warn!(
                        error = %e,
                        points_w = plan.points_w,
                        points_h = plan.points_h,
                        "Retina mode unavailable — falling back to 1× at the point size (upscaled on capture)"
                    );
                    let m = self
                        .host_mode(one_x, may_replace)
                        .context("1× fallback mode")?;
                    (m, true)
                }
                Err(e) => return Err(e.context("applying virtual display plan")),
            };
            Ok(super::AppliedMode {
                points_w: mode.points_w,
                points_h: mode.points_h,
                pixels_w: mode.pixels_w,
                pixels_h: mode.pixels_h,
                fell_back_to_one_x: fell_back,
            })
        }

        /// Ask the current host for `(pixels_w, pixels_h, scale)`; if it can't,
        /// and `may_replace`, start a fresh host at that mode.
        fn host_mode(&mut self, want: (u32, u32, u32), may_replace: bool) -> Result<HostMode> {
            let (pw, ph, scale) = want;
            let display_id = self.display_id;
            let known = self.known_mode();
            let Backend::Host { proc, .. } = &mut self._handle else {
                return Err(anyhow!("not a hosted display"));
            };
            // Already in that mode (e.g. a reconnect at the same size): answer
            // from what WindowServer reports. Asking a pinned host would get
            // "needs-replace" and rebuild a display that is already right.
            if proc.as_ref().is_some_and(|p| !p.is_broken()) {
                if let Some(cur) = known {
                    if super::mode_matches(cur, want) {
                        self.refresh_bounds();
                        return Ok(HostMode {
                            display_id,
                            points_w: cur.0,
                            points_h: cur.1,
                            pixels_w: cur.2,
                            pixels_h: cur.3,
                        });
                    }
                }
            }
            // A healthy, unpinned host that answers "not published" has no
            // better mode to offer a fresh host either (measured: the same
            // size missed again on a replacement), so skip the replace and
            // let the caller's 1x fallback re-mode this host in place
            // (confirmed again 2026-12-02: a replacement missed 1718x1335@2x
            // exactly like the host it replaced).
            let mut replace_allowed = may_replace;
            let mut defer_candidate = false;
            let attempt = match proc.as_mut().filter(|p| !p.is_broken()) {
                Some(p) => {
                    private_api::wait_for_change_slot();
                    match p.command(&format!("mode {pw} {ph} {scale}")) {
                        Ok(HostReply::Ok(m)) => Ok(m),
                        Ok(HostReply::NeedsReplace) => {
                            defer_candidate = true;
                            Err(anyhow!("display host is pinned to its current mode"))
                        }
                        Ok(HostReply::Err(e)) => {
                            if e.contains("not published") {
                                replace_allowed = false;
                            }
                            Err(anyhow!("display host: {e}"))
                        }
                        Err(e) => Err(e),
                    }
                }
                None => Err(anyhow!("no running display host")),
            };
            if proc.as_ref().is_none_or(|p| p.is_broken()) {
                self.last_mode = None;
            }
            match attempt {
                Ok(m) => {
                    if m.display_id != self.display_id {
                        // A kept host (see replace_host) reports its id only
                        // once a mode command succeeds.
                        self.display_id = m.display_id;
                        self.id_cell.set(m.display_id);
                    }
                    self.last_mode = Some(m);
                    self.refresh_bounds();
                    Ok(m)
                }
                // A deferred swap never touches the display the session is on
                // until a reactivation adopts the replacement. On a reactivation
                // it is allowed once, after a stale build was discarded (see
                // `defer_on_reactivation`). Replace-first needs a fresh connection.
                Err(e)
                    if defer_candidate
                        && self.has_swap_notifier()
                        && (replace_allowed || self.defer_on_reactivation) =>
                {
                    self.defer_on_reactivation = false;
                    match self.begin_deferred_swap(want) {
                        Some(m) => Ok(m),
                        None if replace_allowed => {
                            tracing::info!("deferred swap not possible — replacing the display host");
                            self.replace_host(pw, ph, scale)
                        }
                        None => Err(e),
                    }
                }
                Err(e) if replace_allowed => {
                    tracing::info!(
                        reason = %e,
                        pw,
                        ph,
                        scale,
                        "replacing the display host for this connection"
                    );
                    self.replace_host(pw, ph, scale)
                }
                Err(e) => Err(e),
            }
        }

        /// Displays for a multi-monitor client's other monitors. Each entry is
        /// `(dx, dy, width_px, height_px)`: the monitor's offset from the primary
        /// in the client layout, and its size. Replaces any previous extras; an
        /// empty slice removes them. Hosted displays only. Returns the new ids.
        pub fn set_extra_monitors(&mut self, monitors: &[(i32, i32, u32, u32)]) -> Result<Vec<u32>> {
            // Each old helper removes its display under the machine-wide lock.
            self.extras.clear();
            if monitors.is_empty() {
                return Ok(Vec::new());
            }
            if !matches!(self._handle, Backend::Host { .. }) {
                return Err(anyhow!("multi-monitor needs the display host (MACRDP_DISPLAY_HOST)"));
            }
            for &(_, _, w, h) in monitors {
                let (proc, mode) = start_host(super::next_display_serial(), w, h, 1)?;
                self.extras.push((proc, mode.display_id));
            }
            let primary = CGDisplay::new(self.display_id).bounds().origin;
            let first = CGDisplay::new(self.extras[0].1);
            let config = first
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (monitors): CGError {e}"))?;
            for (&(dx, dy, _, _), (_, id)) in monitors.iter().zip(&self.extras) {
                CGDisplay::new(*id)
                    .configure_display_origin(&config, primary.x as i32 + dx, primary.y as i32 + dy)
                    .map_err(|e| anyhow!("CGConfigureDisplayOrigin({id}): CGError {e}"))?;
            }
            first
                .complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (monitors): CGError {e}"))?;
            let ids: Vec<u32> = self.extras.iter().map(|(_, id)| *id).collect();
            tracing::info!(?ids, ?monitors, "extra monitor displays created and arranged");
            Ok(ids)
        }

        /// The display's framebuffer size in pixels (2× points in Retina modes).
        #[allow(
            dead_code,
            reason = "phase 1 of the negotiated-session plan; wired in by a later phase"
        )]
        pub fn backing_pixels(&self) -> (u32, u32) {
            // Not CGDisplayPixelsWide: it reports points for Retina modes.
            // Falls back to helper-reported `last_mode` when
            // CGDisplayCopyDisplayMode returns NULL for a helper-owned display.
            self.known_mode()
                .map(|(_, _, pw, ph)| (pw, ph))
                .unwrap_or((0, 0))
        }

        fn refresh_bounds(&mut self) {
            let bounds = CGDisplay::new(self.display_id).bounds();
            self.origin_pts = (bounds.origin.x, bounds.origin.y);
            self.size_pts = (bounds.size.width, bounds.size.height);
        }

        pub fn display_id(&self) -> u32 {
            self.display_id
        }

        /// Shared id that follows this display if it is ever replaced.
        pub fn id_cell(&self) -> super::DisplayIdCell {
            self.id_cell.clone()
        }

        pub fn origin_pts(&self) -> (f64, f64) {
            self.origin_pts
        }

        pub fn size_pts(&self) -> (f64, f64) {
            self.size_pts
        }

        /// Live-resize the display to a new mode (client-driven session
        /// resize). Re-applies settings with a single mode at the new size
        /// — the WindowServer treats it like a physical monitor changing
        /// resolution (windows re-layout, bounds update) — then polls
        /// `CGDisplayBounds` until the new size is visible (the apply is
        /// async on the WindowServer side; creation has the same
        /// zero-size-rect race, handled there by erroring). The display id
        /// is stable across the resize; the global-space origin can shift,
        /// so both cached values are refreshed. Virtual displays are
        /// always 1:1 points-to-pixels (no HiDPI backing — see the
        /// known-quirks note), so the expected bounds equal the mode size.
        pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
            match &self._handle {
                Backend::InProcess(handle) => handle
                    .apply_mode(width, height, 60)
                    .context("re-applying virtual display mode")?,
                Backend::Host { .. } => {
                    self.host_mode((width, height, 1), false)
                        .context("re-applying virtual display mode")?;
                }
            }

            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                let bounds = CGDisplay::new(self.display_id).bounds();
                if bounds.size.width as u32 == width && bounds.size.height as u32 == height {
                    self.origin_pts = (bounds.origin.x, bounds.origin.y);
                    self.size_pts = (bounds.size.width, bounds.size.height);
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(anyhow!(
                        "virtual display mode applied but CGDisplayBounds still reports \
                         {}x{} (expected {width}x{height}) after 3s — WindowServer hasn't \
                         picked up the new mode",
                        bounds.size.width,
                        bounds.size.height,
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// Re-assert the virtual display at the global origin `(0, 0)` so it
        /// stays the system MAIN display (the one holding the menu bar + Dock)
        /// after a live re-mode. A mode change (`applySettings`) can reset the
        /// display arrangement, knocking the vd off `(0, 0)` — and on the
        /// headless capture/detach path (where `CapturedPrimary`/`DetachedPrimary`
        /// placed the vd at `(0, 0)` precisely to make it main) that moves the
        /// menu bar + Dock back onto the now-blanked physical panel, so they
        /// vanish from the client's view. Headless-only helper: `capture.rs`
        /// calls it right after `resize` when a session tracker is active. No-op
        /// if the vd is already main at `(0, 0)`. Returns whether it had to move.
        pub fn reanchor_as_main(&mut self) -> Result<bool> {
            let vd = CGDisplay::new(self.display_id);
            let b = vd.bounds();
            let origin = (b.origin.x.round() as i32, b.origin.y.round() as i32);
            let main_id = CGDisplay::main().id;
            if origin == (0, 0) && main_id == self.display_id {
                tracing::debug!(
                    display_id = self.display_id,
                    "virtual display still main at (0,0) after re-mode — no re-anchor needed"
                );
                return Ok(false);
            }
            tracing::info!(
                display_id = self.display_id,
                ?origin,
                main_id,
                "virtual display drifted off (0,0)/main after re-mode — re-anchoring so the \
                 menu bar + Dock stay on it"
            );
            let config = vd
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (re-anchor): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0).map_err(|e| {
                anyhow!("CGConfigureDisplayOrigin(vd, 0, 0) (re-anchor): CGError {e}")
            })?;
            vd.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (re-anchor): CGError {e}"))?;
            self.origin_pts = (0.0, 0.0);
            Ok(true)
        }
    }

    /// Promotes a virtual (or any other secondary) display to be the
    /// system's primary — the one at global-coord origin `(0, 0)` that
    /// holds the menu bar and is where new app windows open.
    ///
    /// Implemented as a session-scoped `CGConfigureDisplayOrigin` swap:
    /// the target display is moved to `(0, 0)` and the old primary is
    /// shifted aside. Drop restores the original arrangement; if Drop
    /// doesn't run (signal-driven `std::process::exit`, crash), the
    /// session scope still reverts the layout when the user logs out.
    pub struct PrimaryOverride {
        primary_id: u32,
        primary_old_origin: (i32, i32),
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
    }

    impl PrimaryOverride {
        /// Returns `Ok(Some(_))` after performing the swap, `Ok(None)`
        /// if the virtual display was already the system primary (the
        /// caller wanted that end state, so there's nothing to do and
        /// nothing to restore on shutdown), or `Err` on a real failure.
        pub fn install(virtual_display_id: u32) -> Result<Option<Self>> {
            let main = CGDisplay::main();
            let primary_id = main.id;
            if primary_id == virtual_display_id {
                // macOS auto-placed the vdisplay at (0,0) and made it the
                // menu-bar display — fairly common on first-time vdisplay
                // attach, since macOS persists external-monitor arrangement.
                return Ok(None);
            }

            let main_bounds = main.bounds();
            let primary_old_origin = (
                main_bounds.origin.x.round() as i32,
                main_bounds.origin.y.round() as i32,
            );

            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            // Width we'll shift the old primary by so it sits flush to the
            // right of the (now-primary) virtual display.
            let vd_width = vd_bounds.size.width.round() as i32;

            let config = main
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration failed: CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            main.configure_display_origin(&config, vd_width, 0)
                .map_err(|e| {
                    anyhow!("CGConfigureDisplayOrigin(primary, {vd_width}, 0): CGError {e}")
                })?;
            // ConfigureForSession means the swap reverts on user logout —
            // a free safety net if our explicit restore in Drop doesn't run.
            main.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration: CGError {e}"))?;

            Ok(Some(Self {
                primary_id,
                primary_old_origin,
                virtual_id: virtual_display_id,
                virtual_old_origin,
            }))
        }
    }

    impl Drop for PrimaryOverride {
        fn drop(&mut self) {
            // Best-effort restore. Any error here is a "user's layout is now
            // wrong until logout"-level annoyance, not a panic. Don't fail.
            let main = CGDisplay::new(self.primary_id);
            let config = match main.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "could not begin display reconfig during restore (CGError {e}); \
                         layout will revert on logout"
                    );
                    return;
                }
            };
            let _ = main.configure_display_origin(
                &config,
                self.primary_old_origin.0,
                self.primary_old_origin.1,
            );
            let vd = CGDisplay::new(self.virtual_id);
            let _ = vd.configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            if let Err(e) =
                main.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "could not complete display reconfig during restore (CGError {e}); \
                     layout will revert on logout"
                );
            } else {
                tracing::info!("restored original display arrangement");
            }
        }
    }

    /// Makes the Mac headless except via the virtual display: every
    /// active physical display (built-in panel, any attached external
    /// monitors) is disabled at the WindowServer level — backlight
    /// off, no menu bar, no windows can be placed there, cursor can't
    /// cross onto them.
    ///
    /// Drop re-enables every detached display and restores its
    /// original origin. All CGConfigure transactions here use
    /// `ConfigureForAppOnly`: macOS automatically reverts every
    /// change when this process exits, so even a hard crash (signal,
    /// SIGKILL, panic past unwinding) leaves the panel re-enabled —
    /// no logout dance required. ForAppOnly also avoids the
    /// session-state accumulation that previously made the re-enable
    /// transaction synchronously reject with CGError 1001 on the
    /// second connect/disconnect cycle (and on first cycle of any
    /// run that inherited dirty session state from a prior failed
    /// run).
    pub struct DetachedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Each physical display we disabled, with its origin at
        /// install time (so Drop can put it back where it was).
        detached: Vec<(u32, (i32, i32))>,
        enabler: private_api::DisplayEnabler,
    }

    impl DetachedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let enabler = private_api::DisplayEnabler::load()
                .context("loading CGSConfigureDisplayEnabled private symbol")?;

            // Capture vd's pre-install bounds.
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            let vd_width = vd_bounds.size.width.round() as i32;

            // Discover the displays that need detaching. The normal case is
            // "everything active that isn't the virtual display." Recovery
            // case: a previous DetachedPrimary::drop on this session may have
            // failed to re-enable a physical display, leaving it online but
            // inactive — those won't show up in active_displays. Fall back to
            // online_displays so the reconnect path can pick up that stale
            // disabled set and retry, rather than wedging until logout.
            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let mut detached: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if detached.is_empty() {
                let online = online_displays()
                    .map_err(|e| anyhow!("CGGetOnlineDisplayList: CGError {e}"))?;
                let stuck: Vec<u32> = online
                    .into_iter()
                    .filter(|id| *id != virtual_display_id && !actives.contains(id))
                    .collect();
                if !stuck.is_empty() {
                    tracing::warn!(
                        stuck_count = stuck.len(),
                        "found online-but-inactive physical displays — a previous \
                         restore left them disabled; treating as already-detached"
                    );
                    // No reliable way to recover their original origin (the
                    // disabled state hides their pre-detach bounds). (0, 0)
                    // is the conventional "back to primary" target so Drop
                    // at least won't park them somewhere weirder.
                    detached = stuck.into_iter().map(|id| (id, (0, 0))).collect();
                }
            }
            if detached.is_empty() {
                return Err(anyhow!(
                    "no physical display to detach — the virtual display is the \
                     only active one already"
                ));
            }

            // Any CGDisplay handle works for begin/complete; the config is global.
            let any = CGDisplay::new(virtual_display_id);

            // Tx 1: only origin moves. Mixing the disable into this tx tripped
            // SkyLight badly — the move never reached the disabled display,
            // which then refused to re-enable on Drop (CGError 1001 at
            // complete-time). Keep each transaction single-purpose so the
            // display's state machine stays consistent.
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            let mut x_off = vd_width;
            for (id, _) in &detached {
                let d = CGDisplay::new(*id);
                if d.is_active() {
                    d.configure_display_origin(&config, x_off, 0).map_err(|e| {
                        anyhow!("CGConfigureDisplayOrigin(physical {id}, {x_off}, 0): CGError {e}")
                    })?;
                    x_off += d.bounds().size.width.round() as i32;
                }
            }
            any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}"))?;

            std::thread::sleep(TX_SETTLE);

            // Tx 2: only disables. By now the move has propagated, so disable
            // applies cleanly and the display's last-known position is the
            // shifted one — important because that's what SkyLight will
            // validate against on the eventual re-enable.
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (disable-tx): CGError {e}"))?;
            for (id, _) in &detached {
                if CGDisplay::new(*id).is_active() {
                    enabler.set(config, *id, false)?;
                }
            }
            any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (disable-tx): CGError {e}"))?;

            tracing::info!(
                detached_count = detached.len(),
                "physical displays detached"
            );

            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                detached,
                enabler,
            })
        }
    }

    impl Drop for DetachedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                detached_count = self.detached.len(),
                "DetachedPrimary::drop running — re-enabling physical displays"
            );
            let any = CGDisplay::new(self.virtual_id);

            // Two transactions: re-enable in tx 1, reposition in tx 2.
            // Mixing both in a single transaction trips CGError 1001
            // (kCGErrorIllegalArgument) at complete-time — configure_display_origin
            // on a display that's transitioning disabled→enabled inside the
            // same transaction is rejected, which rolls back the enable too,
            // leaving the displays dark until process exit (ForAppOnly).
            //
            // Enable-tx is retried on failure as a defensive measure; with
            // ForAppOnly scope the per-cycle state stacking that historically
            // forced retries should no longer occur, but CG occasionally
            // returns transient 1001s during display state transitions so the
            // retry stays in as cheap insurance. If retries do exhaust, the
            // ForAppOnly scope guarantees the displays come back the moment
            // this process exits — no logout required.
            const MAX_ENABLE_ATTEMPTS: u32 = 3;
            const ENABLE_RETRY_BACKOFF: Duration = Duration::from_secs(2);
            let mut enable_ok = false;
            for attempt in 1..=MAX_ENABLE_ATTEMPTS {
                let config = match any.begin_configuration() {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(
                            attempt,
                            "could not begin enable-tx during detach restore (CGError {e})"
                        );
                        if attempt < MAX_ENABLE_ATTEMPTS {
                            std::thread::sleep(ENABLE_RETRY_BACKOFF);
                        }
                        continue;
                    }
                };
                for (id, _) in &self.detached {
                    if let Err(e) = self.enabler.set(config, *id, true) {
                        tracing::warn!(attempt, "could not queue enable for display {id} ({e})");
                    }
                }
                match any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly) {
                    Ok(()) => {
                        if attempt > 1 {
                            tracing::info!(attempt, "enable-tx succeeded on retry");
                        }
                        enable_ok = true;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(attempt, "enable-tx complete failed (CGError {e})");
                        if attempt < MAX_ENABLE_ATTEMPTS {
                            std::thread::sleep(ENABLE_RETRY_BACKOFF);
                        }
                    }
                }
            }
            if !enable_ok {
                // The panel is left disabled. On macOS 26.x this is not
                // recoverable in-process (the CGS app-scoped disable only
                // reverts when our CGS connection closes, i.e. on process
                // exit) — so flag it for the overlay watcher, which under
                // launchd will exit to trigger a clean restart (#168).
                DETACH_REENABLE_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
                tracing::warn!(
                    "exhausted enable-tx retries; the built-in display is left \
                     disabled — it re-enables only when this process exits \
                     (ForAppOnly scope). Under launchd macrdp will restart to \
                     restore it (#168)."
                );
                return;
            }

            std::thread::sleep(TX_SETTLE);

            // Now the displays are live again; queue origin restores in a
            // second transaction. Best-effort — a wrong origin is far less
            // bad than a dark display.
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "displays re-enabled but could not begin reposition-tx \
                         (CGError {e}); layout will be wrong until logout"
                    );
                    return;
                }
            };
            for (id, origin) in &self.detached {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(self.virtual_id).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
            {
                tracing::warn!(
                    "displays re-enabled but reposition-tx failed (CGError {e}); \
                     layout will revert to original on process exit"
                );
            } else {
                tracing::info!(
                    detached_count = self.detached.len(),
                    "re-enabled detached displays and restored layout"
                );
            }
        }
    }

    // CGSetDisplayTransferByFormula / CGDisplayRestoreColorSyncSettings —
    // public CoreGraphics gamma-LUT API, not surfaced by the core_graphics
    // crate. Used to force each captured display to render pure black at
    // the output stage regardless of what's still being composited to it
    // (`CGDisplayCapture` alone hasn't actually blanked the panel since
    // ~macOS 10.10 — it only marks the display as exclusively owned).
    //
    // The transfer formula is `output = (max-min) * I^gamma + min`. With
    // min=max=0 the output is zero for every input, so the panel goes
    // black with the backlight still on. Gamma=1 keeps the math well-
    // defined; nothing about the gamma exponent matters when max=min.
    //
    // Per Apple's docs, gamma changes are scoped to the calling process —
    // the WindowServer reverts the LUT when our connection drops, so a
    // hard exit (SIGKILL, panic) auto-restores without a logout dance.
    extern "C" {
        fn CGSetDisplayTransferByFormula(
            display: CGDirectDisplayID,
            red_min: f32,
            red_max: f32,
            red_gamma: f32,
            green_min: f32,
            green_max: f32,
            green_gamma: f32,
            blue_min: f32,
            blue_max: f32,
            blue_gamma: f32,
        ) -> CGError;
        fn CGDisplayRestoreColorSyncSettings();
    }

    // NOTE: a CGDisplayRegisterReconfigurationCallback-based re-blank was tried
    // and REMOVED (2026-07-19). The vd live re-mode is a private CGVirtualDisplay
    // `applySettings`, which resets the physical panels' gamma but does NOT emit a
    // public CGDisplay reconfiguration notification — verified live: the callback
    // registered fine but never fired across many resizes. So the gamma re-assert
    // is driven from the capture path instead (an immediate one after the re-mode
    // + one after each post-resize window-gather sweep, which is the relayout that
    // actually re-resets the gamma ~700 ms in). See capture.rs `sync_virtual_display`.

    /// Alternative "headless while connected" mechanism that takes
    /// **exclusive capture** of every physical display via the public
    /// `CGDisplayCapture` API and forces each captured panel's gamma
    /// LUT to map every input intensity to black via
    /// `CGSetDisplayTransferByFormula(_, 0,0,1, 0,0,1, 0,0,1)`.
    ///
    /// Capture alone doesn't visually blank modern macOS displays —
    /// the "fill with black on capture" behaviour was a 10.x-era
    /// behaviour and is unreliable on contemporary releases. The
    /// gamma trick is the public-API way to force a panel to render
    /// pure black without dragging in AppKit / a run loop. Backlight
    /// stays on (the panel is still powered) but every pixel is
    /// black, and the capture token sinks any local input on the
    /// physical displays.
    ///
    /// Why not `DetachedPrimary`'s approach:
    /// - No `CGSConfigureDisplayEnabled` private symbol involved.
    /// - No `CGError 1001` window because there is no second
    ///   reconfigure transaction interleaved with the state change.
    /// - If the process dies hard (signal, panic, SIGKILL), macOS
    ///   automatically releases every display we captured AND
    ///   reverts the gamma LUT — both are process-scoped, no
    ///   logout required.
    pub struct CapturedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Physical displays we hold a capture token for, with the
        /// pre-install origin so Drop can put them back.
        captured: Vec<(u32, (i32, i32))>,
    }

    impl CapturedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            let vd_width = vd_bounds.size.width.round() as i32;

            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let targets: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if targets.is_empty() {
                return Err(anyhow!(
                    "no physical display to capture — the virtual display is \
                     the only active one already"
                ));
            }

            // Origin tx: vd → (0, 0), physicals shifted aside. Done
            // *before* capture so cursor coords resolved against the
            // vd's bounds line up with the RDP frame's (0, 0). After
            // capture the layout is frozen from our perspective; only
            // the vd is being composited to.
            //
            // ConfigureForSession (NOT ForAppOnly) is load-bearing for live
            // resize: ForAppOnly is process-scoped and never enters the
            // WindowServer's persisted arrangement, which therefore still says
            // "vd at its creation origin, physical is main" — so EVERY live
            // re-mode (`applySettings` on a client resize) re-derived the
            // arrangement from that store and snapped the vd off (0,0)/main
            // (confirmed in the log: `drifted off (0,0)/main after re-mode` on
            // each resize), yanking the menu bar + Dock back to the blanked
            // physical panel and re-stranding windows mid-gather. ForSession
            // persists vd@(0,0) into the session store, so a re-mode has
            // nothing to snap back to. Crash-safety is unchanged: the capture
            // tokens + gamma below are process-scoped regardless (SIGKILL
            // un-blanks the panels), and when the vd vanishes with a dead
            // process the remaining physical automatically becomes main at
            // (0,0) again (a lone display always anchors the arrangement);
            // logout clears the session store as a backstop.
            let any = CGDisplay::new(virtual_display_id);
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            let mut x_off = vd_width;
            for (id, _) in &targets {
                let d = CGDisplay::new(*id);
                if d.is_active() {
                    d.configure_display_origin(&config, x_off, 0).map_err(|e| {
                        anyhow!("CGConfigureDisplayOrigin(physical {id}, {x_off}, 0): CGError {e}")
                    })?;
                    x_off += d.bounds().size.width.round() as i32;
                }
            }
            any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}"))?;

            std::thread::sleep(TX_SETTLE);

            // Capture each physical display. Track successes so a
            // partial failure rolls back cleanly instead of leaving
            // some panels captured and others live.
            let mut held: Vec<(u32, (i32, i32))> = Vec::with_capacity(targets.len());
            for (id, origin) in &targets {
                // SAFETY: CGDisplayCapture takes a display id by value; every successful capture is
                // recorded in `held` and released on the failure path or in Drop.
                let err = unsafe { CGDisplayCapture(*id) };
                if err == 0 {
                    held.push((*id, *origin));
                } else {
                    for (rid, _) in &held {
                        // SAFETY: `rid` was captured by this process just above, so releasing it is
                        // balanced.
                        let _ = unsafe { CGDisplayRelease(*rid) };
                    }
                    return Err(anyhow!(
                        "CGDisplayCapture(display={id}) returned CGError {err} \
                         — another process may already hold this display"
                    ));
                }
            }

            // Force each captured panel's gamma LUT to all-black so the
            // desktop the WindowServer is still compositing to it doesn't
            // visibly show. Best-effort per-display — a gamma-set
            // rejection means that one panel keeps showing the desktop,
            // but the capture is still in effect.
            for (id, _) in &held {
                // SAFETY: CGSetDisplayTransferByFormula takes a display id and plain floats; it
                // only changes that display's gamma, which Drop restores.
                let err = unsafe {
                    CGSetDisplayTransferByFormula(*id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
                };
                if err != 0 {
                    tracing::warn!(
                        "CGSetDisplayTransferByFormula(display={id}) returned \
                         CGError {err} — that panel will keep showing the \
                         desktop, but capture is in effect"
                    );
                }
            }

            tracing::info!(
                captured_count = held.len(),
                "physical displays captured + gamma-blanked"
            );

            // SECURITY: the blanked panel is NOT a lock, and while the capture
            // is engaged the Mac CANNOT be locked at all. Apple menu → Lock
            // Screen (and ⌃⌘Q) appear to work — no error, no feedback — but
            // `loginwindow` cannot draw onto a display this process holds via
            // CGDisplayCapture, so the lock never engages and the session stays
            // live behind the black panel. Experimentally isolated 2026-07-20
            // across ~340 samples / 3 independent signals; `caffeinate` was the
            // obvious suspect and is exonerated (killing it changes nothing).
            // A plain --virtual-display session is unaffected and locks fine.
            //
            // The failure is silent to the user standing at the machine, so we
            // say it loudly here at least once per engage.
            tracing::warn!(
                "SECURITY: while --capture-primary is engaged this Mac CANNOT be \
                 locked — Lock Screen silently does nothing, and the black panel \
                 is gamma trickery (a crash or kill restores a live, unlocked \
                 desktop). Treat the machine as physically unsecured until the \
                 last client disconnects. See docs/known-quirks.md."
            );

            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                captured: held,
            })
        }

        /// Re-apply the all-black gamma LUT to every captured panel. Needed
        /// after a live re-mode (`applySettings` when the client maximizes /
        /// moves to a different-resolution monitor): a display reconfiguration
        /// **resets the gamma tables**, so the blanking installed at `install`
        /// time is lost and the physical panel shows the desktop again. The
        /// capture tokens survive the re-mode (they're process-held), so only
        /// the gamma needs re-asserting. Called SYNCHRONOUSLY from the capture
        /// path right after the re-mode (same timing rule as `reanchor_as_main`
        /// — a few hundred ms late and the desktop has already flashed).
        /// Returns the number of panels that could not be re-blanked (0 = all ok).
                /// See `ShieldedPrimary::retarget_virtual_display`.
        pub fn retarget_virtual_display(&mut self, id: u32) {
            self.virtual_id = id;
        }

pub fn reassert_blanking(&self) -> usize {
            let mut failed = 0usize;
            for (id, _) in &self.captured {
                // SAFETY: CGSetDisplayTransferByFormula takes a display id and plain floats; it
                // only changes that display's gamma, which Drop restores.
                let err = unsafe {
                    CGSetDisplayTransferByFormula(*id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
                };
                if err != 0 {
                    failed += 1;
                    tracing::warn!(
                        "reassert_blanking: CGSetDisplayTransferByFormula(display={id}) \
                         returned CGError {err}"
                    );
                }
            }
            failed
        }
    }

    impl Drop for CapturedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                captured_count = self.captured.len(),
                "CapturedPrimary::drop running — restoring gamma + releasing displays"
            );

            // Restore the gamma LUTs first so the panels become visible
            // again before we hand control back. CGDisplayRestoreColorSyncSettings
            // reverts every display whose LUT THIS process altered to
            // the user's ColorSync profile — it does not clobber gamma
            // changes made by other apps.
            // SAFETY: CGDisplayRestoreColorSyncSettings takes no arguments and only restores gamma
            // tables this process changed.
            unsafe { CGDisplayRestoreColorSyncSettings() };

            // Release the capture tokens. CGDisplayRelease is best-effort
            // from our perspective — any non-zero return just means we
            // never held it (process-scoped capture may have already
            // been auto-released).
            for (id, _) in &self.captured {
                // SAFETY: each id in `captured` was captured by this process, and this Drop
                // releases it once.
                let err = unsafe { CGDisplayRelease(*id) };
                if err != 0 {
                    tracing::warn!(
                        "CGDisplayRelease(display={id}) returned CGError {err} \
                         — display may already be released"
                    );
                }
            }

            std::thread::sleep(TX_SETTLE);

            // Best-effort restore of the pre-install origins.
            let any = CGDisplay::new(self.virtual_id);
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "displays released but could not begin reposition-tx \
                         (CGError {e}); layout will revert on process exit"
                    );
                    return;
                }
            };
            for (id, origin) in &self.captured {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(self.virtual_id).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            // ConfigureForSession (NOT ForAppOnly) — MUST match `install`'s
            // ConfigureForSession. `install` persists "vd@(0,0) is main" into the
            // WindowServer's session store; if this restore reverts the origins
            // only process-scoped (ForAppOnly), that store STILL says the vd is
            // main while the live arrangement puts the physical back at (0,0) —
            // and the Dock/menu bar (which follow the main display) then
            // *sometimes* follow the persisted vd off-screen on disconnect
            // ("the Dock disappears"). Persisting the restore updates the store to
            // "physical@(0,0) is main again", so it agrees with reality and the
            // Dock stays put. Crash-safety is unchanged: on SIGKILL/panic drop
            // never runs, the vd vanishes with the process, and the lone physical
            // auto-becomes main at (0,0); logout clears the session store.
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "displays released but reposition-tx failed (CGError {e}); \
                     layout will revert on process exit"
                );
            } else {
                tracing::info!(
                    captured_count = self.captured.len(),
                    "released captured displays and restored layout"
                );
            }
        }
    }

    /// Headless blanking via an opaque black **shield window** over each
    /// physical panel, drawn by the `macrdpshield` helper process.
    ///
    /// Third headless mode alongside [`DetachedPrimary`] and
    /// [`CapturedPrimary`]. The arrangement half is identical to
    /// `CapturedPrimary` — vd to `(0, 0)` as system main, physicals shifted
    /// aside, completed `ConfigureForSession` (see that type for why ForSession
    /// is load-bearing across live re-modes and on disconnect). What differs is
    /// how the panel is hidden:
    ///
    /// | | `CapturedPrimary` | `ShieldedPrimary` |
    /// |---|---|---|
    /// | hides the desktop with | all-black gamma LUT | an opaque black window |
    /// | survives a live re-mode | **no** — macOS resets gamma on every display reconfiguration, so it must be re-asserted, and a write *during* the reconfiguration does not stick (irreducible ~250 ms desktop flash) | **yes** — a window is not gamma; nothing to re-assert, no flash |
    /// | Mac can be locked | **no** — `loginwindow` cannot draw onto a display held by `CGDisplayCapture` | **yes** — no capture is taken |
    /// | local cursor | confined off the panel by the capture | **not confined** — see below |
    /// | crash safety | process-scoped; SIGKILL auto-reverts | helper self-exits when its parent dies |
    ///
    /// **Security trade-off, stated plainly.** Dropping `CGDisplayCapture` is
    /// what makes the machine lockable again, but capture was also what kept the
    /// local pointer off the panel. Under a shield, someone physically at the Mac
    /// can move the pointer — which is shared global state, so it yanks the
    /// remote user's cursor out of the virtual display. Their *clicks* are
    /// swallowed (the shield window takes mouse events), and their keystrokes go
    /// wherever focus already was, exactly as under capture (capture never
    /// blocked the keyboard). Net: this mode trades "a local person can disturb
    /// the pointer" for "the Mac can actually be locked", which is the better
    /// posture for an unattended machine — but it is a real trade, not a
    /// free win.
    ///
    /// **Fail-open by design.** If the helper cannot be reached, `install`
    /// fails and the mode refuses to engage rather than reporting success over a
    /// visible desktop. If the helper dies mid-session the panel becomes
    /// visible — the same end state as a SIGKILLed `CapturedPrimary`, whose
    /// gamma is likewise process-scoped.
    pub struct ShieldedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Physical displays we shielded, with the pre-install origin so Drop
        /// can put them back.
        shielded: Vec<(u32, (i32, i32))>,
        /// Whether `install` moved the vd to `(0,0)` as main. `false` in the
        /// default keep-physical-main mode, in which case `Drop` has no
        /// arrangement to restore (it only lowers the shields).
        moved_arrangement: bool,
        /// Physical displays whose vd-mirror `install` broke (single-panel
        /// auto-mirror hardware). `Drop` re-mirrors them so the built-in panel
        /// shows the desktop again between sessions. Empty on hardware where
        /// the vd extends rather than mirrors.
        broke_mirror: Vec<u32>,
    }

    /// Whether `--shield-primary` should keep the PHYSICAL panel as the system
    /// main display instead of moving the vd to `(0, 0)` as main.
    ///
    /// This exists because making the vd main (as `CapturedPrimary` does, and as
    /// shield originally copied) puts the lock screen where nobody can see it:
    /// `loginwindow` draws on the main display, so on a shielded session ⌃⌘Q
    /// locked the Mac but rendered the password field on the *headless* vd, with
    /// the physical panel showing the live desktop (live-observed 2026-07-20).
    /// Keeping the physical panel main puts the lock screen back on the physical
    /// panel where it is visible (corroborated by the capture-off positive
    /// control, which also drew the lock on the physical main display).
    ///
    /// The trade-off: with the vd not main, the menu bar + Dock stay on the
    /// (shielded/black) physical panel rather than on the display the client
    /// sees — so the remote desktop loses them. You cannot have the lock visible
    /// AND the Dock on the vd; they are the same `(0,0)`/main bit. Default on
    /// (lock visibility wins); `MACRDP_SHIELD_KEEP_PHYSICAL_MAIN=0` restores the
    /// old vd-as-main behaviour for A/B comparison.
    pub fn shield_keeps_physical_main() -> bool {
        match crate::tunables::var("MACRDP_SHIELD_KEEP_PHYSICAL_MAIN") {
            Ok(v) => v != "0" && !v.eq_ignore_ascii_case("false") && !v.is_empty(),
            Err(_) => true,
        }
    }

    /// Re-mirror `panels` onto the vd — the undo of the `install` mirror-break
    /// on single-panel auto-mirror hardware. One function because it MUST run
    /// from three places with identical semantics: `Drop` (clean disconnect),
    /// and both of `install`'s post-mirror-break failure paths (SHOW-exhaust
    /// and a failed arrangement tx). The failure paths matter as much as Drop:
    /// they `return Err` before `Self` exists, so Drop never runs — without an
    /// explicit re-mirror there, the `ConfigureForAppOnly` break would persist
    /// for the PROCESS lifetime (macrdp keeps serving after a failed install),
    /// leaving the local user an un-mirrored, displaced, empty desktop panel.
    /// Re-mirroring also subsumes the displace-tx's origin change — a mirrored
    /// panel has no independent origin — so no separate restore is needed.
    /// Best-effort by contract (callers are teardown paths): failures are
    /// logged, and the ForAppOnly scope still self-reverts on process exit.
    fn remirror_onto_vd(vd_id: u32, panels: &[u32]) {
        if panels.is_empty() {
            return;
        }
        let vd = CGDisplay::new(vd_id);
        match vd.begin_configuration() {
            Ok(config) => {
                for id in panels {
                    let _ = CGDisplay::new(*id).configure_display_mirror_of_display(&config, &vd);
                }
                if let Err(e) =
                    vd.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                {
                    tracing::warn!(
                        "re-mirror tx failed (CGError {e}); the built-in panel stays a \
                         separate display until the next connect or process exit"
                    );
                } else {
                    tracing::info!(
                        remirrored_count = panels.len(),
                        "restored the vd→physical mirror"
                    );
                }
            }
            Err(e) => tracing::warn!("could not begin re-mirror tx (CGError {e})"),
        }
    }

    impl ShieldedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            let vd_width = vd_bounds.size.width.round() as i32;

            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let mut targets: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if targets.is_empty() {
                // No *active* physical display — but on single-panel hardware
                // creating the vd makes macOS mirror the built-in INTO the vd,
                // which drops the physical out of the active list (it reads
                // online-but-inactive) even though it is very much still lit and
                // showing the desktop. Without this fallback `install` fails with
                // "no physical display to shield" and the overlay watcher's error
                // arm only warns — so the session proceeds with the desktop fully
                // VISIBLE, silently defeating the whole point of the mode. Fall
                // back to CGGetOnlineDisplayList (which includes mirrored /
                // disabled panels) and shield those, exactly as
                // DetachedPrimary/CapturedPrimary already do. The origin is
                // unknowable while mirrored/disabled, so use (0, 0) — Drop only
                // repositions when it actually moved the arrangement, and the
                // default keep-physical-main path moves nothing.
                let online = online_displays()
                    .map_err(|e| anyhow!("CGGetOnlineDisplayList: CGError {e}"))?;
                let mirrored: Vec<u32> = online
                    .into_iter()
                    .filter(|id| *id != virtual_display_id && !actives.contains(id))
                    .collect();
                if !mirrored.is_empty() {
                    tracing::warn!(
                        mirrored_count = mirrored.len(),
                        "no ACTIVE physical display to shield, but found \
                         online-but-inactive panel(s) (mirrored into the virtual \
                         display, or left disabled by a prior session) — shielding \
                         those so the desktop is covered"
                    );
                    targets = mirrored.into_iter().map(|id| (id, (0, 0))).collect();
                }
            }
            // If STILL empty after the online-display fallback above, there is
            // no physical panel in ANY state (active, mirrored, or disabled) —
            // not merely inactive. This is the lid-closed case: a closed lid
            // removes the built-in panel from the display subsystem entirely
            // (unlike sleep/idle, which leaves it "online but inactive" and
            // caught by the fallback above). With no panel present at all,
            // there is nothing rendering a desktop for anyone to see, so
            // there's genuinely nothing to shield — proceed with `targets`
            // empty rather than failing. `install` naturally degrades to a
            // no-op shield (SHOW's `need` is 0, trivially satisfied; the
            // mirror-break/displace/arrangement blocks below are all gated on
            // a non-empty `targets`/`broke_mirror` so they no-op too), which
            // matters because failing here means the whole watcher's
            // `Ok(ovr) =>` branch — restore-windows and the connect-time
            // window gather — never runs, silently.
            if targets.is_empty() {
                tracing::info!(
                    "no physical display found in any state (not even online-but- \
                     inactive) — likely the lid is closed. Nothing is showing the \
                     desktop, so there's nothing to shield; proceeding with an \
                     empty shield."
                );
            }

            // Break any mirror a physical shares with the vd BEFORE shielding.
            // On single-panel hardware macOS mirrors the vd onto the built-in
            // panel, which is fatal to a window-based blank two ways: (1) the
            // mirror set collapses to ONE screen in `NSScreen.screens` (the vd),
            // so the helper — which shields everything in NSScreen minus the vd —
            // has nothing separate to cover; (2) even if it did, a mirrored
            // panel is the SAME framebuffer as the vd, so a black window can't
            // hide one without hiding what the client sees. Un-mirroring makes
            // the physical its own independent display the helper can cover while
            // the vd stays visible to the client. `ConfigureForAppOnly` keeps it
            // process-scoped (SIGKILL/crash auto-reverts, like capture's gamma
            // and detach's disable); `Drop` restores the mirror on a clean
            // disconnect. A no-op on hardware where the vd extends rather than
            // mirrors (no target reports `mirrors_display() == vd`).
            let broke_mirror: Vec<u32> = targets
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| CGDisplay::new(*id).mirrors_display() == virtual_display_id)
                .collect();
            // Set when the displace-tx below succeeds; the window-gather that
            // depends on it is deferred until install is KNOWN to succeed, so a
            // failed install can't first sweep the user's windows onto a vd
            // they cannot see locally.
            let mut displaced = false;
            if !broke_mirror.is_empty() {
                let any = CGDisplay::new(virtual_display_id);
                // kCGNullDirectDisplay (id 0) as the mirror master = "mirror
                // nothing" = break the mirror.
                let null_master = CGDisplay::new(0);
                let unmirror = || -> Result<()> {
                    let config = any.begin_configuration().map_err(|e| {
                        anyhow!("CGBeginDisplayConfiguration (unmirror-tx): CGError {e}")
                    })?;
                    for id in &broke_mirror {
                        CGDisplay::new(*id)
                            .configure_display_mirror_of_display(&config, &null_master)
                            .map_err(|e| {
                                anyhow!(
                                    "CGConfigureDisplayMirrorOfDisplay(break {id}): CGError {e}"
                                )
                            })?;
                    }
                    any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                        .map_err(|e| {
                            anyhow!("CGCompleteDisplayConfiguration (unmirror-tx): CGError {e}")
                        })
                };
                unmirror().context(
                    "could not break the vd↔physical mirror — refusing to engage \
                     --shield-primary rather than shield a display that shares the \
                     client's framebuffer",
                )?;
                tracing::info!(
                    unmirrored_count = broke_mirror.len(),
                    "broke the vd→physical mirror so the built-in panel is a \
                     separate, shieldable display (reverts on disconnect / exit)"
                );

                // Displace the newly-separate physical(s) OFF the vd's origin —
                // load-bearing on single-panel auto-mirror hardware, and the fix
                // for "reconnect shows my windows, then a few seconds later the
                // desktop goes blank" (2026-07-22). Breaking the mirror leaves
                // the built-in panel a SEPARATE framebuffer that still sits at
                // the SAME bounds as the vd (both at (0,0), 1728×1084 here). The
                // user's app windows stay on the built-in; the client watches the
                // vd; so once the mirror breaks the client sees an empty vd
                // (wallpaper + its own menu bar) — the "reset to blank desktop".
                // The window-gather (capture.rs, on the connect re-mode) is meant
                // to sweep those windows onto the vd, but with both displays at
                // IDENTICAL bounds "move to the vd's top-left" is also inside the
                // physical, so macOS keeps the window there and the sweep is a
                // no-op. Moving the physical aside (x = vd_width) gives the vd
                // sole ownership of (0,0): the windows travel with the physical,
                // land off the vd, and the gather then relocates them onto the vd
                // unambiguously — exactly how the keep_physical_main=false
                // `arrange()` path already works. ForAppOnly so a SIGKILL/crash
                // auto-reverts (like the mirror-break itself); Drop's re-mirror
                // resets the origin regardless, so no extra restore is needed.
                // Only fires when a mirror was actually broken, so multi-panel
                // hardware (physicals already at their own origins) is untouched.
                //
                // CAVEAT (known, accepted): pinning the vd at (0,0) makes the vd
                // the system MAIN display, which is in tension with the
                // keep_physical_main default (whose point is that loginwindow
                // draws the lock screen on the physical main). On auto-mirror
                // hardware this changes nothing in practice — the vd is already
                // main even while idle (it is the mirror MASTER), so the
                // physical was never main here and the lock-screen-visibility
                // property never held on this hardware class to begin with.
                // Lock-while-shielded on the single-panel path is UNVERIFIED;
                // if it matters for a deployment, test ⌃⌘Q on a live shielded
                // session before relying on it (see the shield notes in
                // docs/known-quirks.md).
                let displace = || -> Result<()> {
                    let any = CGDisplay::new(virtual_display_id);
                    let config = any.begin_configuration().map_err(|e| {
                        anyhow!("CGBeginDisplayConfiguration (displace-tx): CGError {e}")
                    })?;
                    // Pin the vd at (0,0) so it owns the origin the client sees…
                    vd.configure_display_origin(&config, 0, 0)
                        .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
                    // …and push each unmirrored physical to the right of it.
                    let mut x_off = vd_width;
                    for id in &broke_mirror {
                        let d = CGDisplay::new(*id);
                        d.configure_display_origin(&config, x_off, 0).map_err(|e| {
                            anyhow!(
                                "CGConfigureDisplayOrigin(physical {id}, {x_off}, 0): CGError {e}"
                            )
                        })?;
                        x_off += d.bounds().size.width.round().max(1.0) as i32;
                    }
                    // ConfigureForSession, NOT ForAppOnly — the #161/#162 lesson
                    // replayed on this path, from a live re-strand (2026-07-22):
                    // with ForAppOnly the WindowServer's session store never
                    // learns the displaced arrangement, and a TRAILING relayout
                    // re-derives window placement from the stale store — a
                    // window the connect-time gather had already parked on the
                    // vd was observed re-stranded onto the physical's region
                    // minutes later ("chrome window is not showing"), exactly
                    // the whack-a-mole `CapturedPrimary` hit before its
                    // ForSession fix. Crash-safety holds by the same #162
                    // argument: if macrdp dies, the vd vanishes and the lone
                    // physical auto-anchors at (0,0) regardless of the store (a
                    // single display always anchors the arrangement), and Drop's
                    // re-mirror makes the stored origin moot on a clean
                    // disconnect (a mirrored panel has no independent origin).
                    any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                        .map_err(|e| {
                            anyhow!("CGCompleteDisplayConfiguration (displace-tx): CGError {e}")
                        })
                };
                // Non-fatal: if the displace fails the shield still covers the
                // panel (privacy intact); the only loss is the client seeing an
                // empty vd until a manual Ctrl+Alt+G. Don't strand the session.
                if let Err(e) = displace() {
                    tracing::warn!(
                        error = %e,
                        "could not displace the shielded physical off the vd origin — the \
                         remote may see an empty desktop until Ctrl+Alt+G gathers windows"
                    );
                } else {
                    tracing::info!(
                        displaced_count = broke_mirror.len(),
                        "moved the shielded physical panel(s) off the vd origin so app \
                         windows gather onto the display the client sees"
                    );
                    displaced = true;
                }

                // Let the un-mirror + displace settle so the newly-separate
                // physical appears in NSScreen.screens AND the helper finishes
                // the shield relayout its own screen-parameters observer kicks
                // off, before we send the explicit SHOW below — otherwise SHOW
                // races that relayout and the helper is too busy to answer within
                // the read timeout (observed: the 1 s timeout firing while the
                // helper's window was already up).
                std::thread::sleep(Duration::from_millis(600));
            }

            // Raise the shields BEFORE the arrangement change. The origin tx
            // moves the vd to (0,0) and pushes the physicals aside, which is
            // itself a visible relayout on the physical panel; shielding first
            // means the user never sees it. (CapturedPrimary has the opposite
            // order because its gamma write would be reset by the tx anyway.)
            // Exclude the vd; the helper shields everything else it can see.
            // Phrased as an exclude list so a monitor attached mid-session is
            // covered too (the helper re-derives on screen-layout changes) —
            // an include list is a snapshot and would silently miss it.
            //
            // Retry until the helper confirms it covered every target: right
            // after a mirror-break the helper is relaying out its own shields
            // from the screen-change notification and can be transiently slow to
            // answer (read timeout) or answer before NSScreen has updated to
            // include the newly-separate panel (a short count). Neither is a real
            // failure; a retry a beat later succeeds. The ack (`count >= targets`)
            // is what proves the desktop is actually covered — a display absent
            // from NSScreen.screens (asleep/mid-wake) is skipped silently on the
            // helper side, so without it we could report a shielded-but-visible
            // desktop.
            // Backoff, not a flat retry: the helper can stay busy well past a
            // second. Observed live 2026-07-22 — a flat 4×300 ms (~5 s worst
            // case) EXHAUSTED and the mode refused to engage, leaving the panel
            // visible for the whole session. The helper was not wedged (a
            // manual SHOW moments later answered instantly); it was busy
            // relaying out across the mirror-break screen change *while*
            // macrdp's own post-resize gather sweep was moving 10 windows
            // through the WindowServer. So the tail is much longer than the
            // typical case, which is what backoff is for: the common path still
            // settles in ~300 ms, and a slow one gets ~13 s before we give up.
            //
            // Bounded deliberately rather than "retry until it works": this runs
            // on a `tokio::spawn`ed watcher task, so the whole loop blocks a
            // runtime worker (see the `crate::shield` module docs). ~13 s is the
            // most that seems defensible against that; if it is ever exhausted
            // again the fix is to move `install` onto a blocking thread rather
            // than to keep widening this.
            const SHOW_BACKOFF_MS: [u64; 6] = [300, 500, 800, 1200, 1600, 2000];
            let need = targets.len();
            let mut shielded_count = 0u16;
            let mut last_err: Option<anyhow::Error> = None;
            for (attempt, backoff) in SHOW_BACKOFF_MS
                .iter()
                .map(Some)
                .chain(std::iter::once(None)) // final attempt: no trailing sleep
                .enumerate()
            {
                match crate::shield::show(&[virtual_display_id]) {
                    Ok(n) => {
                        shielded_count = n;
                        if usize::from(n) >= need {
                            last_err = None;
                            break;
                        }
                        last_err = Some(anyhow!(
                            "shield helper covered only {n} of {need} display(s)"
                        ));
                    }
                    Err(e) => last_err = Some(e),
                }
                // Visible in the log, so a future engage failure shows how many
                // attempts it burned rather than only the final error.
                if let Some(e) = last_err.as_ref() {
                    tracing::debug!(
                        attempt = attempt + 1,
                        error = %e,
                        "shield SHOW not acknowledged yet — retrying"
                    );
                }
                match backoff {
                    Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                    None => break,
                }
            }
            if usize::from(shielded_count) < need {
                let _ = crate::shield::hide();
                // Undo the mirror-break (which also undoes the displace) — we
                // return before `Self` exists, so Drop will never do it, and
                // the ForAppOnly break would otherwise outlive this failed
                // engage for the whole process lifetime: an un-mirrored,
                // displaced, empty panel in front of the local user.
                remirror_onto_vd(virtual_display_id, &broke_mirror);
                return Err(last_err
                    .unwrap_or_else(|| anyhow!("shield show failed"))
                    .context(
                        "could not raise the shield windows over every physical display \
                     — refusing to engage --shield-primary rather than leave one visible",
                    ));
            }

            // Arrangement: whether to move the vd to (0,0) as system main.
            //
            // keep_physical_main = true (default): SKIP the move entirely. The
            // physical panel stays main, so the lock screen (which loginwindow
            // draws on main) renders on the physical panel where it is visible.
            // The cost is that the vd is not main, so the remote desktop's menu
            // bar + Dock stay on the physical (shielded) panel. See
            // `shield_keeps_physical_main`.
            //
            // keep_physical_main = false: the old behaviour — move vd → (0,0),
            // physicals aside. Remote gets the menu bar + Dock, but the lock
            // screen renders on the invisible headless vd (refuted 2026-07-20).
            let keep_physical_main = shield_keeps_physical_main();
            if keep_physical_main {
                tracing::info!(
                    "--shield-primary: keeping the PHYSICAL panel as system main so a \
                     lock screen stays visible locally (the vd is NOT moved to (0,0)). \
                     Trade-off: the remote desktop's menu bar + Dock stay on the \
                     shielded physical panel. Set MACRDP_SHIELD_KEEP_PHYSICAL_MAIN=0 \
                     for the old vd-as-main behaviour."
                );
            } else {
                // Origin tx: vd → (0, 0), physicals shifted aside. See
                // `CapturedPrimary::install` for the full ConfigureForSession
                // rationale — it is identical here and equally load-bearing.
                //
                // CRITICAL: from here on the shields are UP, but no `Self` exists
                // yet — so `Drop` cannot run and there is nothing to lower them.
                // A bare `?` on any step below would return `Err` and strand a
                // black screen over the user's desktop for the life of the process
                // (macrdp keeps running; the watcher just logs the failed install).
                // So the fallible remainder runs in a closure whose `Err` we
                // intercept to lower the shields before propagating.
                let arrange = || -> Result<()> {
                    let any = CGDisplay::new(virtual_display_id);
                    let config = any.begin_configuration().map_err(|e| {
                        anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}")
                    })?;
                    vd.configure_display_origin(&config, 0, 0)
                        .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
                    let mut x_off = vd_width;
                    for (id, _) in &targets {
                        let d = CGDisplay::new(*id);
                        if d.is_active() {
                            d.configure_display_origin(&config, x_off, 0).map_err(|e| {
                                anyhow!(
                                    "CGConfigureDisplayOrigin(physical {id}, {x_off}, 0): CGError {e}"
                                )
                            })?;
                            x_off += d.bounds().size.width.round() as i32;
                        }
                    }
                    any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                        .map_err(|e| {
                            anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}")
                        })?;
                    Ok(())
                };
                if let Err(e) = arrange() {
                    tracing::warn!(
                        "arrangement transaction failed after the shields were raised — \
                         lowering them so the desktop is not left blacked out"
                    );
                    if let Err(he) = crate::shield::hide() {
                        // Both failed. Say so loudly: the screen is black and we
                        // could not clear it. It will clear when macrdp exits (the
                        // helper self-exits with its parent).
                        tracing::error!(
                            "could not lower the shields after a failed install: {he:#} — \
                             the physical display will stay black until macrdp exits"
                        );
                    }
                    // Same rationale as the SHOW-exhaust path above: no `Self`
                    // yet ⇒ no Drop ⇒ the mirror-break would outlive this
                    // failed engage. Undo it before propagating.
                    remirror_onto_vd(virtual_display_id, &broke_mirror);
                    return Err(e);
                }

                std::thread::sleep(TX_SETTLE);

                // The tx moved the panels, so re-fit the shields to their new
                // frames. The helper also re-fits itself on the screen-parameters
                // notification; this is the belt to that suspenders, and is cheap
                // because SHOW reconciles rather than stacking.
                if let Err(e) = crate::shield::show(&[virtual_display_id]) {
                    tracing::warn!("could not re-fit shields after the arrangement tx: {e:#}");
                }
            }

            tracing::info!(
                shielded_count = targets.len(),
                "physical displays shielded with black windows"
            );
            tracing::info!(
                "NOTE: --shield-primary does NOT capture the displays, so this Mac \
                 CAN still be locked normally (unlike --capture-primary). The \
                 trade-off is that a person at the machine can move the pointer, \
                 which disturbs the remote cursor; their clicks are swallowed."
            );

            if displaced {
                // The displace pushed the user's windows OFF the vd (they
                // travelled with the physical). Now pull them back onto the vd —
                // this is the step that actually makes the client see them.
                // Deliberately HERE, after every fallible step: install has
                // succeeded, so the windows can't be swept onto a vd the user
                // ends up unable to see (a failed install re-mirrors instead).
                // Detached + delayed so it runs after the displace has
                // registered in the WindowServer and doesn't block this
                // watcher-task's install. Two sweeps for the same reason
                // capture.rs uses two: the WindowServer relayout from the
                // displace has variable timing and can trail the first sweep.
                // A no-op second sweep is cheap.
                let vd_for_gather = virtual_display_id;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(900));
                    let first = crate::input::gather_windows_onto_display(vd_for_gather);
                    std::thread::sleep(Duration::from_millis(1000));
                    let second = crate::input::gather_windows_onto_display(vd_for_gather);
                    if first > 0 || second > 0 {
                        tracing::info!(
                            first,
                            second,
                            display_id = vd_for_gather,
                            "gathered windows onto the vd after displacing the shielded panel"
                        );
                    }
                });
            }

            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                shielded: targets,
                moved_arrangement: !keep_physical_main,
                broke_mirror,
            })
        }

        /// Re-fit the shields, **fire-and-forget on a detached thread**.
        ///
        /// Unlike [`CapturedPrimary::reassert_blanking`] — a pair of
        /// synchronous CG calls costing microseconds — this is a loopback round
        /// trip to another process. The call sites in `capture.rs` run on the
        /// latency-sensitive resize path (one of them while holding the
        /// `VirtualDisplay` mutex, and three more from the post-gather sweep),
        /// so doing it inline would put a multi-second worst case — a dead or
        /// wedged helper — onto a hot path and hold that mutex across it.
        ///
        /// Detaching is safe precisely because this call is **not required for
        /// correctness**: a shield window survives a display reconfiguration
        /// (that is the entire premise of the mode), and the helper re-derives
        /// its shields on every screen-layout change anyway. This is belt to
        /// that suspenders, sent because the private `CGVirtualDisplay
        /// applySettings` is known not to emit a public reconfiguration event.
        ///
        /// Always returns 0 (nothing to report synchronously); failures are
        /// logged from the thread.
        /// The session moved to a replacement virtual display (deferred swap):
        /// keep it out of the shields and the arrangement bookkeeping.
        pub fn retarget_virtual_display(&mut self, id: u32) {
            self.virtual_id = id;
        }

        pub fn reassert_blanking(&self) -> usize {
            let vd = self.virtual_id;
            std::thread::spawn(move || {
                if let Err(e) = crate::shield::show(&[vd]) {
                    tracing::warn!("could not re-fit shields after a display change: {e:#}");
                }
            });
            0
        }
    }

    impl Drop for ShieldedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                shielded_count = self.shielded.len(),
                "ShieldedPrimary::drop running — lowering shields + restoring layout"
            );

            // Lower the shields first so the panels are usable again even if
            // the arrangement restore below fails.
            if let Err(e) = crate::shield::hide() {
                tracing::warn!(
                    "could not lower the shield windows: {e:#} — they will vanish \
                     when the helper exits with this process"
                );
            }

            // Restore any vd→physical mirror `install` broke, so the built-in
            // panel shows the desktop again between sessions. The un-mirror was
            // `ConfigureForAppOnly` (process-scoped), so it only self-reverts on
            // process EXIT — a clean disconnect keeps the process alive, so we
            // must re-mirror explicitly here or the built-in is left a separate,
            // empty extended desktop.
            remirror_onto_vd(self.virtual_id, &self.broke_mirror);

            // In keep-physical-main mode `install` never moved the arrangement,
            // so there is nothing to restore — lowering the shields (and any
            // re-mirror above) is the whole teardown.
            if !self.moved_arrangement {
                tracing::info!("lowered shields (no arrangement was moved)");
                return;
            }

            let any = CGDisplay::new(self.virtual_id);
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "shields lowered but could not begin reposition-tx \
                         (CGError {e}); layout will revert on logout"
                    );
                    return;
                }
            };
            for (id, origin) in &self.shielded {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(self.virtual_id).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            // ConfigureForSession — MUST match `install`, for exactly the reason
            // spelled out in `CapturedPrimary`'s Drop (a ForAppOnly restore
            // leaves the persisted store saying "vd is main" and the Dock
            // sometimes follows it off-screen on disconnect).
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "shields lowered but reposition-tx failed (CGError {e}); \
                     layout will revert on logout"
                );
            } else {
                tracing::info!(
                    shielded_count = self.shielded.len(),
                    "lowered shields and restored layout"
                );
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use anyhow::{anyhow, Result};

    pub fn online_display_facts() -> Vec<crate::negotiator::host::OnlineDisplay> {
        Vec::new()
    }
    pub fn virtual_display_available() -> bool {
        false
    }
    pub fn session_is_on_console() -> Option<bool> {
        // No GUI session concept off macOS; the Linux build is a compile stub.
        None
    }

    /// No detach path off macOS, so nothing ever leaves a panel stuck.
    pub fn take_detach_reenable_failed() -> bool {
        false
    }

    /// No screen-lock concept off macOS — definitively not locked, not
    /// "unknown" (there's nothing to fail to look up).
    pub fn screen_is_locked() -> Option<bool> {
        Some(false)
    }

    pub struct VirtualDisplay;

    impl VirtualDisplay {
        pub fn new(_width: u32, _height: u32, _refresh_hz: u32) -> Result<Self> {
            Err(anyhow!(
                "virtual display is macOS-only — this binary was built for a \
                 different target"
            ))
        }
        pub fn new_planned(_plan: &crate::negotiator::display::DisplayPlan) -> Result<Self> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn apply_plan(
            &mut self,
            _plan: &crate::negotiator::display::DisplayPlan,
        ) -> Result<super::AppliedMode> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn apply_plan_with(
            &mut self,
            _plan: &crate::negotiator::display::DisplayPlan,
            _may_replace: bool,
        ) -> Result<super::AppliedMode> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn known_mode(&self) -> Option<(u32, u32, u32, u32)> {
            None
        }
        pub fn backing_pixels(&self) -> (u32, u32) {
            (0, 0)
        }
        pub fn set_swap_notifier(&mut self, _n: std::sync::Arc<dyn Fn() + Send + Sync>) {}
        pub fn swap_pending(&self) -> bool {
            false
        }
        pub fn pending_swap_matches(&self, _wanted: Option<&[(u32, u32, u32)]>) -> bool {
            false
        }
        pub fn discard_pending_swap_on_finish(&mut self) {}
        pub fn keep_pending_swap(&mut self) {}
        pub fn complete_pending_swap(
            &mut self,
            _block: bool,
            _wanted: Option<&[(u32, u32, u32)]>,
            _superseded: &dyn Fn() -> bool,
        ) -> Option<Result<super::SwapOutcome>> {
            None
        }
        pub fn plan_modes(
            &self,
            _plan: &crate::negotiator::display::DisplayPlan,
        ) -> Option<[(u32, u32, u32); 2]> {
            None
        }
        pub fn release_discarded(&mut self) {}
        pub fn is_in_mode(&self, _want: (u32, u32, u32)) -> bool {
            false
        }
        pub fn set_extra_monitors(&mut self, _m: &[(i32, i32, u32, u32)]) -> Result<Vec<u32>> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn id_cell(&self) -> super::DisplayIdCell {
            super::DisplayIdCell::default()
        }
        pub fn display_id(&self) -> u32 {
            0
        }
        pub fn origin_pts(&self) -> (f64, f64) {
            (0.0, 0.0)
        }
        pub fn size_pts(&self) -> (f64, f64) {
            (0.0, 0.0)
        }
        pub fn resize(&mut self, _width: u32, _height: u32) -> Result<()> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn reanchor_as_main(&mut self) -> Result<bool> {
            Err(anyhow!("virtual display is macOS-only"))
        }
    }

    pub struct PrimaryOverride;

    impl PrimaryOverride {
        pub fn install(_virtual_display_id: u32) -> Result<Option<Self>> {
            Err(anyhow!("primary-display override is macOS-only"))
        }
    }

    pub struct DetachedPrimary;

    impl DetachedPrimary {
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display detach is macOS-only"))
        }
    }

    pub struct CapturedPrimary;

    impl CapturedPrimary {
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display capture is macOS-only"))
        }
        pub fn reassert_blanking(&self) -> usize {
            0
        }
        pub fn retarget_virtual_display(&mut self, _id: u32) {}
    }

    pub struct ShieldedPrimary;

    impl ShieldedPrimary {
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display shielding is macOS-only"))
        }
        pub fn reassert_blanking(&self) -> usize {
            0
        }
        pub fn retarget_virtual_display(&mut self, _id: u32) {}
    }
}

/// On-device tests: each creates a real virtual display. WindowServer brings only
/// one virtual display online per process, so run each test in its own process,
/// a few seconds apart (never in parallel — display churn overloads the machine):
///
/// ```text
/// for t in display_colorspace_is_srgb one_x_plan_is_one_to_one retina_plan_gets_2x_backing \
///          select_mode_verifies_and_falls_back resizes_keep_working_after_a_fallback; do
///   cargo test --bin viga virtual_display::planned_tests::$t -- --ignored --exact; sleep 3
/// done
/// ```
#[cfg(all(test, target_os = "macos"))]
mod planned_tests {
    use super::VirtualDisplay;
    use crate::negotiator::display::{plan_display, ClientMonitor, DisplayPlan};

    fn plan(w: u32, h: u32, s: u32) -> DisplayPlan {
        plan_display(ClientMonitor {
            width_px: w,
            height_px: h,
            desktop_scale_pct: s,
        })
    }

    /// Convert pure red from the display's colour space into sRGB.
    fn srgb_red_in_display_space(id: u32) -> [f64; 3] {
        use core_foundation::base::TCFType;
        use core_foundation::string::CFString;
        type CGColorSpaceRef = *const std::ffi::c_void;
        type CGColorRef = *const std::ffi::c_void;
        extern "C" {
            fn CGDisplayCopyColorSpace(display: u32) -> CGColorSpaceRef;
            fn CGColorSpaceCreateWithName(
                name: core_foundation::string::CFStringRef,
            ) -> CGColorSpaceRef;
            fn CGColorCreate(space: CGColorSpaceRef, components: *const f64) -> CGColorRef;
            fn CGColorCreateCopyByMatchingToColorSpace(
                space: CGColorSpaceRef,
                intent: i32,
                color: CGColorRef,
                options: *const std::ffi::c_void,
            ) -> CGColorRef;
            fn CGColorGetComponents(color: CGColorRef) -> *const f64;
        }
        // SAFETY: test-only and run by hand on a Mac. The display colour space, the named sRGB
        // space and a four-component RGBA colour are valid inputs, and the converted colour has at
        // least three components; a null result would fail this ignored test, not the server.
        unsafe {
            let disp = CGDisplayCopyColorSpace(id);
            let srgb = CGColorSpaceCreateWithName(
                CFString::new("kCGColorSpaceSRGB").as_concrete_TypeRef(),
            );
            let red = CGColorCreate(disp, [1.0, 0.0, 0.0, 1.0].as_ptr());
            // 1 = kCGRenderingIntentRelativeColorimetric
            let conv = CGColorCreateCopyByMatchingToColorSpace(srgb, 1, red, std::ptr::null());
            let c = CGColorGetComponents(conv);
            [*c, *c.add(1), *c.add(2)]
        }
    }

    #[test]
    #[ignore = "needs WindowServer"]
    fn retina_plan_gets_2x_backing() {
        // Whether macOS picks Retina also depends on the claimed panel size
        // (600×338 mm): 1920×1080 pt is Retina there, 1280×720 pt falls back to 1×.
        // With MACRDP_RETINA_VD unset (the default) the client gets 1× at its pixels.
        let vd = VirtualDisplay::new_planned(&plan(3840, 2160, 200)).expect("create");
        assert_eq!(vd.backing_pixels(), (3840, 2160));
        if crate::tunables::truthy("MACRDP_RETINA_VD") {
            assert_eq!(vd.size_pts(), (1920.0, 1080.0));
        } else {
            assert_eq!(vd.size_pts(), (3840.0, 2160.0));
        }
    }

    #[test]
    #[ignore = "needs WindowServer"]
    fn one_x_plan_is_one_to_one() {
        let vd = VirtualDisplay::new_planned(&plan(1714, 1288, 100)).expect("create");
        assert_eq!(vd.backing_pixels(), (1714, 1288));
    }

    #[test]
    #[ignore = "needs WindowServer"]
    fn select_mode_verifies_and_falls_back() {
        let mut vd = VirtualDisplay::new_planned(&plan(1920, 1080, 100)).expect("create");
        let applied = vd.apply_plan(&plan(3000, 2000, 150)).expect("apply");
        if applied.fell_back_to_one_x {
            assert_eq!((applied.pixels_w, applied.pixels_h), (3000, 2000));
        } else {
            assert_eq!(
                (
                    applied.points_w,
                    applied.points_h,
                    applied.pixels_w,
                    applied.pixels_h
                ),
                (2000, 1333, 4000, 2666)
            );
        }
        assert_eq!(vd.backing_pixels(), (applied.pixels_w, applied.pixels_h));
    }

    /// A realistic resize sequence on one display, about one change a second.
    /// Every step must land at the client's pixel size — Retina, or the 1×
    /// fallback when macOS won't default to Retina (it won't right after 1× at the
    /// same point size: 1920×1080 → 3840×2160@2×) — and a Retina size after a
    /// fallback must still come up Retina, i.e. the display never gets pinned.
    #[test]
    #[ignore = "needs WindowServer"]
    fn resizes_keep_working_after_a_fallback() {
        let mut vd = VirtualDisplay::new_planned(&plan(3440, 1440, 100)).expect("create");
        let (mut fell_back, mut retina_after_fallback) = (false, false);
        for (w, h, s) in [
            (1920, 1080, 100),
            (3840, 2160, 200),
            (3428, 2576, 200), // 4:3 Retina: macOS may default to 1×
            (2560, 1440, 100),
            (5120, 2880, 200),
            (3440, 1440, 100),
        ] {
            let p = plan(w, h, s);
            let applied = vd
                .apply_plan(&p)
                .unwrap_or_else(|e| panic!("{w}x{h}@{s}%: {e:#}"));
            assert_eq!((applied.pixels_w, applied.pixels_h), (w, h), "{w}x{h}@{s}%");
            assert_eq!(vd.backing_pixels(), (w, h));
            eprintln!(
                "{w}x{h}@{s}%: fell_back_to_one_x={}",
                applied.fell_back_to_one_x
            );
            retina_after_fallback |= fell_back && s == 200 && !applied.fell_back_to_one_x;
            fell_back |= applied.fell_back_to_one_x;
        }
        assert!(
            !fell_back || retina_after_fallback || !crate::tunables::truthy("MACRDP_RETINA_VD"),
            "no Retina mode came up after a fallback: the display is pinned"
        );
    }

    #[test]
    #[ignore = "needs WindowServer"]
    fn display_colorspace_is_srgb() {
        let vd = VirtualDisplay::new_planned(&plan(1920, 1080, 100)).expect("create");
        let red = srgb_red_in_display_space(vd.display_id());
        assert!(
            (red[0] - 1.0).abs() < 0.01 && red[1].abs() < 0.01 && red[2].abs() < 0.01,
            "{red:?}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod monitor_tests {
    use super::VirtualDisplay;
    use core_graphics::display::CGDisplay;

    /// On-device (run in a GUI or login-window session): a primary display plus
    /// two extra monitor displays, placed right of and left of the primary.
    #[test]
    #[ignore = "creates virtual displays; run on a test machine"]
    fn extra_monitors_are_arranged_like_the_client() {
        let mut vd = VirtualDisplay::new(1280, 720, 60).expect("primary display");
        let ids = vd
            .set_extra_monitors(&[(1280, 0, 1024, 768), (-800, 0, 800, 600)])
            .expect("extra displays");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let p = CGDisplay::new(vd.display_id()).bounds();
        for (id, (dx, w)) in ids.iter().zip([(1280.0, 1024.0), (-800.0, 800.0)]) {
            let b = CGDisplay::new(*id).bounds();
            println!("display {id}: origin {:?} size {:?}", b.origin, b.size);
            assert_eq!((b.origin.x - p.origin.x, b.size.width), (dx, w));
        }
        vd.set_extra_monitors(&[]).expect("remove extras");
        println!("MONITOR-TEST-OK");
    }
}

#[cfg(test)]
mod swap_tests {
    use super::{acceptable_modes, fallback_target, hosted_target, mode_matches, swap_still_wanted};
    use crate::negotiator::display::{plan_display, ClientMonitor};

    fn plan(w: u32, h: u32, scale: u32) -> crate::negotiator::display::DisplayPlan {
        plan_display(ClientMonitor {
            width_px: w,
            height_px: h,
            desktop_scale_pct: scale,
        })
    }

    #[test]
    fn hosted_target_retina_and_one_x() {
        let p = plan(3436, 2670, 200);
        assert_eq!(hosted_target(&p, true), (3436, 2670, 2));
        assert_eq!(hosted_target(&p, false), (3436, 2670, 1));
    }

    #[test]
    fn a_build_for_the_laptop_is_not_used_for_the_big_screen() {
        // 2026-12-01 17:45: built for a 1194×868 connection, finished while a
        // 3436×2670 connection was waiting.
        let laptop = hosted_target(&plan(1194, 868, 200), true);
        let laptop_1x = fallback_target(&plan(1194, 868, 200), true);
        let big = acceptable_modes(&plan(3436, 2670, 200), true);
        assert!(!swap_still_wanted(laptop, Some(&big)));
        assert!(!swap_still_wanted(laptop_1x, Some(&big)));
        assert!(swap_still_wanted(big[0], Some(&big)));
    }

    #[test]
    fn a_build_that_settled_for_1x_still_serves_its_plan() {
        let p = plan(3436, 2670, 200);
        let modes = acceptable_modes(&p, true);
        assert!(swap_still_wanted(fallback_target(&p, true), Some(&modes)));
    }

    #[test]
    fn the_retina_fallback_keeps_the_ui_size() {
        // 2026-12-02: 3436×2670 at 200% fell back to 1× at 3436×2670 and
        // everything was half size. The fallback is 1× at the point size.
        let p = plan(3436, 2670, 200);
        assert_eq!(fallback_target(&p, true), (1718, 1335, 1));
        // A 1× display at client pixels no longer counts as serving the plan,
        // so a reconnect re-plans away from it.
        assert!(!acceptable_modes(&p, true).contains(&(3436, 2670, 1)));
        // Without Retina the plan is 1× at client pixels, as configured.
        assert_eq!(fallback_target(&p, false), (3436, 2670, 1));
    }

    #[test]
    fn with_no_plan_a_build_is_taken() {
        assert!(swap_still_wanted((1194, 868, 2), None));
    }

    #[test]
    fn mode_matches_checks_points_and_pixels() {
        assert!(mode_matches((1718, 1335, 3436, 2670), (3436, 2670, 2)));
        assert!(!mode_matches((3436, 2670, 3436, 2670), (3436, 2670, 2)));
        assert!(mode_matches((1194, 868, 1194, 868), (1194, 868, 1)));
        assert!(!mode_matches((1194, 868, 1194, 868), (3436, 2670, 1)));
        assert!(!mode_matches((0, 0, 0, 0), (0, 0, 0)));
    }

    #[test]
    fn display_serials_are_unique_and_skip_zero() {
        use super::{format_display_serial, next_display_serial};
        assert_eq!(format_display_serial(0x1234, 1), (0x1234 << 12) | 1);
        assert_eq!(format_display_serial(0x1234, 0), (0x1234 << 12) | 1);
        assert_eq!(format_display_serial(0x1234, 0x1000), (0x1234 << 12) | 1);

        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let s = next_display_serial();
            assert_ne!(s & 0xFFF, 0, "low 12-bit sequence must never be 0");
            assert!(seen.insert(s), "duplicate serial {s:#x}");
        }
    }

    #[test]
    fn mode_to_target_extracts_actual_scale_for_swap_matching() {
        use super::mode_to_target;
        assert_eq!(mode_to_target(1718, 1335, 3436, 2670), Some((3436, 2670, 2)));
        assert_eq!(mode_to_target(1718, 1335, 1718, 1335), Some((1718, 1335, 1)));
        assert_eq!(mode_to_target(0, 1335, 3436, 2670), None);
        assert_eq!(mode_to_target(1718, 1335, 3436, 1335), None);

        // A background build originally requested as 3436×2670@2x that fell back
        // to 1× 1718×1335 satisfies a session that wants 1718×1335@1x.
        let actual = mode_to_target(1718, 1335, 1718, 1335).unwrap();
        let wanted_1x = acceptable_modes(&plan(1718, 1335, 100), false);
        assert!(swap_still_wanted(actual, Some(&wanted_1x)));
    }

    #[test]
    fn prune_retiring_drops_offline_and_expired_entries() {
        use super::prune_retiring;
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let max_age = Duration::from_secs(30);
        let fresh = now - Duration::from_secs(5);
        let edge = now - Duration::from_secs(30);
        let stale = now - Duration::from_secs(31);

        let mut entries = vec![
            (10, fresh), // online & fresh -> keep
            (11, fresh), // offline & fresh -> prune
            (12, edge),  // online & at exact max_age -> keep
            (13, stale), // online & older than max_age -> prune
        ];
        let online = [10, 12, 13, 99];

        let pending = prune_retiring(&mut entries, &online, now, max_age);
        assert_eq!(pending, vec![10, 12]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 10);
        assert_eq!(entries[1].0, 12);

        // Once 10 and 12 leave the online list, nothing remains.
        let pending = prune_retiring(&mut entries, &[99], now, max_age);
        assert!(pending.is_empty());
        assert!(entries.is_empty());
    }

    #[test]
    fn discarded_swap_error_is_recognized() {
        use super::{is_discarded_swap_error, DISCARDED_SWAP_ERR};
        assert!(is_discarded_swap_error(&anyhow::anyhow!(DISCARDED_SWAP_ERR)));
        assert!(!is_discarded_swap_error(&anyhow::anyhow!(
            "background display host vanished"
        )));
    }
}
