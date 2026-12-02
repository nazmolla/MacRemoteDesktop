//! Display sizing and scale rules (spec §7.2, docs/research/2026-09-29-hidpi-virtual-display.md).

/// Virtual displays are registered with an 8192×8192 maximum (MS-RDPBCGR limit).
pub const MAX_BACKING_PX: u32 = 8192;

/// Minimum point size for a Retina mode: macOS rejects sub-640×480 point
/// modes as unusable for desktop GUI, burning ~12 s polling before falling back.
pub const MIN_RETINA_POINTS_W: u32 = 640;
pub const MIN_RETINA_POINTS_H: u32 = 480;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientMonitor {
    pub width_px: u32,
    pub height_px: u32,
    /// Desktop scale factor in percent as sent by the client; 0 = not sent.
    pub desktop_scale_pct: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleMode {
    /// 1× mode at the client's pixel size.
    OneX,
    /// Retina mode whose backing equals the client's pixel size exactly.
    Retina,
    /// Retina mode captured down to the client's pixel size (GPU scaling).
    RetinaDownscaled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayPlan {
    /// Virtual display mode size in points.
    pub points_w: u32,
    pub points_h: u32,
    /// Select the Retina (2× backing) twin of the mode.
    pub hidpi: bool,
    /// Pixel size sent to the client (= the client monitor size).
    pub capture_w: u32,
    pub capture_h: u32,
    pub mode: ScaleMode,
    pub reason: String,
}

fn div_round(n: u32, d: u32) -> u32 {
    (n * 2 + d) / (2 * d)
}

pub fn plan_display(m: ClientMonitor) -> DisplayPlan {
    let (w, h) = (m.width_px, m.height_px);
    let one_x = |reason: String| DisplayPlan {
        points_w: w,
        points_h: h,
        hidpi: false,
        capture_w: w,
        capture_h: h,
        mode: ScaleMode::OneX,
        reason,
    };
    let scale = m.desktop_scale_pct;
    if scale == 0 {
        return one_x(format!("1× at {w}×{h}: client sent no scale factor"));
    }
    if scale < 113 {
        return one_x(format!("1× at {w}×{h}: client scale {scale}%"));
    }
    let (pw, ph) = if scale >= 188 {
        (w.div_ceil(2), h.div_ceil(2))
    } else {
        (div_round(w * 100, scale), div_round(h * 100, scale))
    };
    if pw < MIN_RETINA_POINTS_W || ph < MIN_RETINA_POINTS_H {
        return one_x(format!(
            "1× at {w}×{h}: Retina {pw}×{ph} pt for {scale}% is below {MIN_RETINA_POINTS_W}×{MIN_RETINA_POINTS_H} pt minimum"
        ));
    }
    if 2 * pw > MAX_BACKING_PX || 2 * ph > MAX_BACKING_PX {
        return one_x(format!(
            "1× at {w}×{h}: Retina backing {}×{} for {scale}% would exceed {MAX_BACKING_PX} px",
            2 * pw,
            2 * ph
        ));
    }
    let exact = 2 * pw == w && 2 * ph == h;
    let mode = if exact {
        ScaleMode::Retina
    } else {
        ScaleMode::RetinaDownscaled
    };
    let note = if scale > 200 {
        " (macOS renders at most 2×; UI sized as 200%)"
    } else {
        ""
    };
    DisplayPlan {
        points_w: pw,
        points_h: ph,
        hidpi: true,
        capture_w: w,
        capture_h: h,
        mode,
        reason: format!(
            "Retina {pw}×{ph} pt ({}×{} px){} for client {w}×{h} at {scale}%{note}",
            2 * pw,
            2 * ph,
            if exact { "" } else { ", downscaled on capture" }
        ),
    }
}

/// One planned display of a multi-monitor session: where the client shows it
/// (its virtual-desktop origin) and how the Mac display is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorPlan {
    pub left: i32,
    pub top: i32,
    pub primary: bool,
    pub plan: DisplayPlan,
}

/// Plan one display per client monitor. `None` when the client announced
/// fewer than two monitors: the single-display path stays as it is. Each
/// monitor uses its own scale, falling back to the session's. The primary
/// comes first.
pub fn plan_monitors(
    monitors: &[ironrdp_acceptor::ClientMonitor],
    session_scale_pct: u32,
) -> Option<Vec<MonitorPlan>> {
    if monitors.len() < 2 {
        return None;
    }
    let mut plans: Vec<MonitorPlan> = monitors
        .iter()
        .map(|m| {
            // Inclusive rectangle; H.264 codes in 2-pixel units, so round down to even.
            let w = ((m.right - m.left + 1).max(2) as u32) & !1;
            let h = ((m.bottom - m.top + 1).max(2) as u32) & !1;
            MonitorPlan {
                left: m.left,
                top: m.top,
                primary: m.primary,
                plan: plan_display(ClientMonitor {
                    width_px: w,
                    height_px: h,
                    desktop_scale_pct: m.desktop_scale_factor.unwrap_or(session_scale_pct),
                }),
            }
        })
        .collect();
    plans.sort_by_key(|p| !p.primary);
    Some(plans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(w: u32, h: u32, s: u32) -> ClientMonitor {
        ClientMonitor {
            width_px: w,
            height_px: h,
            desktop_scale_pct: s,
        }
    }

    #[test]
    fn plan_display_100_percent_is_one_to_one() {
        let p = plan_display(m(1920, 1080, 100));
        assert_eq!(
            (p.points_w, p.points_h, p.hidpi, p.capture_w, p.capture_h),
            (1920, 1080, false, 1920, 1080)
        );
        assert_eq!(p.mode, ScaleMode::OneX);
    }

    #[test]
    fn plan_display_treats_missing_scale_as_100() {
        let p = plan_display(m(1714, 1287, 0));
        assert_eq!((p.points_w, p.points_h, p.hidpi), (1714, 1287, false));
        assert!(p.reason.contains("no scale"), "{}", p.reason);
    }

    #[test]
    fn plan_display_200_percent_is_pixel_exact_retina() {
        let p = plan_display(m(3840, 2160, 200));
        assert_eq!(
            (p.points_w, p.points_h, p.hidpi, p.capture_w, p.capture_h),
            (1920, 1080, true, 3840, 2160)
        );
        assert_eq!(p.mode, ScaleMode::Retina);
    }

    #[test]
    fn plan_display_150_percent_renders_retina_then_downscales() {
        let p = plan_display(m(3840, 2160, 150));
        assert_eq!(
            (p.points_w, p.points_h, p.hidpi, p.capture_w, p.capture_h),
            (2560, 1440, true, 3840, 2160)
        );
        assert_eq!(p.mode, ScaleMode::RetinaDownscaled);
    }

    #[test]
    fn plan_display_odd_height_at_150_rounds_points() {
        let p = plan_display(m(1714, 1287, 150));
        assert_eq!(
            (p.points_w, p.points_h, p.capture_w, p.capture_h),
            (1143, 858, 1714, 1287)
        );
    }

    #[test]
    fn plan_display_odd_height_at_200_is_downscaled_not_exact() {
        let p = plan_display(m(1714, 1287, 200));
        assert_eq!((p.points_w, p.points_h), (857, 644));
        assert_eq!(p.mode, ScaleMode::RetinaDownscaled);
    }

    #[test]
    fn plan_display_falls_back_when_backing_exceeds_max() {
        let p = plan_display(m(7680, 4320, 125));
        assert_eq!((p.points_w, p.points_h, p.hidpi), (7680, 4320, false));
        assert_eq!(p.mode, ScaleMode::OneX);
        assert!(p.reason.contains("8192"), "{}", p.reason);
    }

    #[test]
    fn plan_display_8k_at_200_fits() {
        let p = plan_display(m(7680, 4320, 200));
        assert_eq!((p.points_w, p.points_h, p.hidpi), (3840, 2160, true));
    }

    #[test]
    fn plan_display_scales_above_200_use_retina_at_half() {
        let p = plan_display(m(3840, 2160, 300));
        assert_eq!((p.points_w, p.points_h, p.hidpi), (1920, 1080, true));
        assert!(p.reason.contains("300%"), "{}", p.reason);
    }

    #[test]
    fn plan_display_skips_retina_below_640x480_points() {
        let p = plan_display(m(1194, 868, 200));
        assert_eq!(
            (p.points_w, p.points_h, p.hidpi, p.capture_w, p.capture_h),
            (1194, 868, false, 1194, 868)
        );
        assert_eq!(p.mode, ScaleMode::OneX);
        assert!(p.reason.contains("640×480"), "{}", p.reason);

        // Just below width or height cutoff -> 1×.
        assert_eq!(plan_display(m(1278, 960, 200)).mode, ScaleMode::OneX);
        assert_eq!(plan_display(m(1280, 958, 200)).mode, ScaleMode::OneX);

        // At and above cutoff -> Retina.
        let min_ok = plan_display(m(1280, 960, 200));
        assert_eq!((min_ok.points_w, min_ok.points_h, min_ok.hidpi), (640, 480, true));
        assert_eq!(min_ok.mode, ScaleMode::Retina);

        let big = plan_display(m(3436, 2670, 200));
        assert_eq!(
            (big.points_w, big.points_h, big.hidpi, big.capture_w, big.capture_h),
            (1718, 1335, true, 3436, 2670)
        );
        assert_eq!(big.mode, ScaleMode::Retina);
    }
}

#[cfg(test)]
mod monitor_plan_tests {
    use super::*;
    use ironrdp_acceptor::ClientMonitor as Wire;

    fn wire(left: i32, right: i32, bottom: i32, primary: bool, scale: Option<u32>) -> Wire {
        Wire { left, top: 0, right, bottom, primary, desktop_scale_factor: scale, ..Wire::default() }
    }

    #[test]
    fn one_monitor_keeps_the_single_display_path() {
        assert!(plan_monitors(&[wire(0, 1919, 1079, true, None)], 100).is_none());
        assert!(plan_monitors(&[], 100).is_none());
    }

    #[test]
    fn plans_each_monitor_primary_first() {
        let p = plan_monitors(
            &[wire(-1920, -1, 1079, false, Some(100)), wire(0, 3439, 1439, true, None)],
            100,
        )
        .unwrap();
        assert_eq!(p.len(), 2);
        assert!(p[0].primary && p[0].left == 0);
        assert_eq!((p[0].plan.capture_w, p[0].plan.capture_h), (3440, 1440));
        assert_eq!((p[1].left, p[1].plan.capture_w), (-1920, 1920));
    }

    #[test]
    fn odd_sizes_round_down_to_even() {
        let p = plan_monitors(&[wire(0, 1714, 1286, true, None), wire(1715, 2714, 999, false, None)], 100).unwrap();
        assert_eq!((p[0].plan.capture_w, p[0].plan.capture_h), (1714, 1286));
        assert_eq!(p[1].plan.capture_w, 1000);
    }
}
