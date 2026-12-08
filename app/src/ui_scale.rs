//! The size of the text on the console's screen. The sizes of the interface
//! are written for a 3.5-inch panel at 640×480; a panel that packs more
//! pixels per inch gets them scaled up, so the text has the same physical
//! size on every console.

/// Pixels per inch of a 640×480 panel of 3.5 inches, the density the sizes
/// are written for.
const REFERENCE_PPI: f32 = 800.0 / 3.5;

/// The most the density scales the sizes. The Flip's 2.8-inch panel would
/// need 1.46, which leaves too few rows on screen.
const MAX_DEVICE: f32 = 1.25;

/// The factor for a screen of `width`×`height` pixels with a panel of
/// `inches`, between 1 and [`MAX_DEVICE`]. Lower densities get 1, so the
/// sizes never shrink on a console the sizes were written for.
pub fn device_scale(width: u32, height: u32, inches: f32) -> f32 {
    let diagonal = (width as f32).hypot(height as f32);
    (diagonal / inches / REFERENCE_PPI).clamp(1.0, MAX_DEVICE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_3_5_inch_panels_keep_the_sizes() {
        let scale = device_scale(640, 480, 3.5);
        assert!((scale - 1.0).abs() < 1e-4, "got {scale}");
    }

    #[test]
    fn the_flip_scales_up_to_the_cap() {
        // 752×560 on 2.8 inches is 1.46 times the density: capped.
        assert_eq!(device_scale(752, 560, 2.8), MAX_DEVICE);
        // 640×480 on the same panel (Onion's normal mode) is 1.25.
        let scale = device_scale(640, 480, 2.8);
        assert!((scale - 1.25).abs() < 1e-4, "got {scale}");
    }

    #[test]
    fn a_sparser_screen_is_not_shrunk() {
        assert_eq!(device_scale(480, 320, 3.5), 1.0);
    }
}
