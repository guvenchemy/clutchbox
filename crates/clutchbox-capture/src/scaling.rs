use clutchbox_core::config::ScalingMode;

/// Integer pixel rectangle (left, top, right, bottom) matching Win32 `RECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PixelRect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }
}

/// Computes GPU source & destination rects for ANY input resolution (`4:3`, `1:1`, `5:4`, `16:10`,
/// `16:9`, `21:9`, etc.) mapped into `(dst_w, dst_h)` under `mode`.
/// Output dimensions are aligned to even pixels for clean NV12 4:2:0 chroma subsampling.
pub fn compute_scaling_rects(
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    mode: ScalingMode,
) -> (PixelRect, PixelRect) {
    let full_src = PixelRect {
        left: 0,
        top: 0,
        right: src_w as i32,
        bottom: src_h as i32,
    };
    let full_dst = PixelRect {
        left: 0,
        top: 0,
        right: dst_w as i32,
        bottom: dst_h as i32,
    };

    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (full_src, full_dst);
    }

    match mode {
        ScalingMode::StretchToFill => (full_src, full_dst),
        ScalingMode::FitLetterbox => {
            let src_aspect = f64::from(src_w) / f64::from(src_h);
            let dst_aspect = f64::from(dst_w) / f64::from(dst_h);

            if (src_aspect - dst_aspect).abs() < 0.002 {
                return (full_src, full_dst);
            }

            let (fit_w, fit_h) = if src_aspect < dst_aspect {
                // Narrower than output (e.g. 4:3, 1:1, 5:4, 16:10 into 16:9) -> pillarbox left/right
                let h = dst_h;
                let w = align_even_clamped((f64::from(dst_h) * src_aspect).round() as u32, dst_w);
                (w, h)
            } else {
                // Wider than output (e.g. 21:9 into 16:9) -> letterbox top/bottom
                let w = dst_w;
                let h = align_even_clamped((f64::from(dst_w) / src_aspect).round() as u32, dst_h);
                (w, h)
            };

            let left = align_even(((dst_w - fit_w) / 2) as i32);
            let top = align_even(((dst_h - fit_h) / 2) as i32);
            let dst = PixelRect {
                left,
                top,
                right: (left + fit_w as i32).min(dst_w as i32),
                bottom: (top + fit_h as i32).min(dst_h as i32),
            };
            (full_src, dst)
        }
        ScalingMode::CropToFill => {
            let src_aspect = f64::from(src_w) / f64::from(src_h);
            let dst_aspect = f64::from(dst_w) / f64::from(dst_h);

            if (src_aspect - dst_aspect).abs() < 0.002 {
                return (full_src, full_dst);
            }

            let (crop_w, crop_h) = if src_aspect > dst_aspect {
                // Source is wider (e.g. 21:9 -> 16:9) -> crop left/right
                let h = src_h;
                let w = align_even_clamped((f64::from(src_h) * dst_aspect).round() as u32, src_w);
                (w, h)
            } else {
                // Source is taller/narrower (e.g. 4:3 or 1:1 -> 16:9) -> crop top/bottom
                let w = src_w;
                let h = align_even_clamped((f64::from(src_w) / dst_aspect).round() as u32, src_h);
                (w, h)
            };

            let left = align_even(((src_w - crop_w) / 2) as i32);
            let top = align_even(((src_h - crop_h) / 2) as i32);
            let src = PixelRect {
                left,
                top,
                right: (left + crop_w as i32).min(src_w as i32),
                bottom: (top + crop_h as i32).min(src_h as i32),
            };
            (src, full_dst)
        }
    }
}

fn align_even(v: i32) -> i32 {
    v & !1
}

fn align_even_clamped(v: u32, max: u32) -> u32 {
    (v.min(max) & !1).max(2.min(max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretch_to_fill_handles_4_3_1_1_and_16_10() {
        for (w, h) in [(1280, 960), (1080, 1080), (1680, 1050), (1280, 1024)] {
            let (src, dst) = compute_scaling_rects(w, h, 1920, 1080, ScalingMode::StretchToFill);
            assert_eq!((src.width(), src.height()), (w as i32, h as i32));
            assert_eq!((dst.width(), dst.height()), (1920, 1080));
        }
    }

    #[test]
    fn fit_letterbox_centers_1_1_4_3_16_10_and_21_9() {
        // 1:1 (1080x1080) into 1920x1080 -> 1080x1080 centered at x=420..1500
        let (_, dst_1_1) = compute_scaling_rects(1080, 1080, 1920, 1080, ScalingMode::FitLetterbox);
        assert_eq!(dst_1_1.width(), 1080);
        assert_eq!(dst_1_1.height(), 1080);
        assert_eq!(dst_1_1.left, 420);

        // 4:3 (1280x960) into 1920x1080 -> 1440x1080 centered at x=240..1680
        let (_, dst_4_3) = compute_scaling_rects(1280, 960, 1920, 1080, ScalingMode::FitLetterbox);
        assert_eq!(dst_4_3.width(), 1440);
        assert_eq!(dst_4_3.left, 240);

        // 16:10 (1680x1050) into 1920x1080 -> 1728x1080 centered
        let (_, dst_16_10) =
            compute_scaling_rects(1680, 1050, 1920, 1080, ScalingMode::FitLetterbox);
        assert_eq!(dst_16_10.width(), 1728);
        assert_eq!(dst_16_10.height(), 1080);

        // Ultrawide 21:9 (2560x1080) into 1920x1080 -> letterbox top/bottom
        let (_, dst_uw) = compute_scaling_rects(2560, 1080, 1920, 1080, ScalingMode::FitLetterbox);
        assert_eq!(dst_uw.width(), 1920);
        assert_eq!(dst_uw.height(), 810);
    }

    #[test]
    fn crop_to_fill_crops_ultrawide_cleanly() {
        let (src, dst) = compute_scaling_rects(2560, 1080, 1920, 1080, ScalingMode::CropToFill);
        assert_eq!(src.width(), 1920);
        assert_eq!(src.height(), 1080);
        assert_eq!(src.left, 320);
        assert_eq!((dst.width(), dst.height()), (1920, 1080));
    }
}
