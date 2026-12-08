//! The size of the text on the console's screen. The sizes of the interface
//! are written for a 3.5-inch panel at 640×480. A panel that packs more
//! pixels per inch gets them scaled up, so the text has the same physical
//! size on every console.

/// A screen: its native resolution and the diagonal of its panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    pub width: u32,
    pub height: u32,
    pub inches: f32,
}

impl Panel {
    /// Pixels per inch along the diagonal.
    pub fn ppi(self) -> f32 {
        (self.width as f32).hypot(self.height as f32) / self.inches
    }
}

/// The panel the sizes are written for: 640×480 on 3.5 inches.
const REFERENCE: Panel = Panel {
    width: 640,
    height: 480,
    inches: 3.5,
};

/// The most the density scales the sizes. A 2.8-inch panel at 752×560 would
/// need 1.46, which leaves too few rows on screen.
const MAX_DEVICE: f32 = 1.25;

/// The factor for `panel`, between 1 and [`MAX_DEVICE`]. A panel less dense
/// than the reference gets 1, so the sizes never shrink.
pub fn device_scale(panel: &Panel) -> f32 {
    (panel.ppi() / REFERENCE.ppi()).clamp(1.0, MAX_DEVICE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLIP: Panel = Panel {
        width: 752,
        height: 560,
        inches: 2.8,
    };
    const STANDARD: Panel = Panel {
        width: 640,
        height: 480,
        inches: 3.5,
    };

    #[test]
    fn the_3_5_inch_panels_keep_the_sizes() {
        let scale = device_scale(&STANDARD);
        assert!((scale - 1.0).abs() < 1e-4, "got {scale}");
    }

    #[test]
    fn the_2_8_inch_panel_scales_up_to_the_cap() {
        // 752×560 on 2.8 inches is 1.46 times the density: capped.
        assert_eq!(device_scale(&FLIP), MAX_DEVICE);
    }

    #[test]
    fn a_sparser_panel_is_not_shrunk() {
        let sparse = Panel {
            width: 480,
            height: 320,
            inches: 3.5,
        };
        assert_eq!(device_scale(&sparse), 1.0);
    }
}
