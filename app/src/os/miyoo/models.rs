//! The four Miyoo models that Kiln runs on. They share the SoC and the
//! firmware layout, and differ in the panel and in the lid: the Flip and the
//! Mini Flip are clamshells, the Plus and the Mini are not.

use crate::ui_scale::Panel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// Clamshell, 2.8-inch panel at 752×560.
    MiniFlip,
    /// Standard, 3.5-inch panel at 640×480.
    MiniPlus,
    /// Standard, 2.8-inch panel at 752×560.
    Mini,
    /// Clamshell, 3.5-inch panel at 640×480.
    Flip,
}

impl Model {
    /// The name of the model, as Kiln shows it.
    pub fn name(self) -> &'static str {
        match self {
            Model::MiniFlip => "Miyoo Mini Flip",
            Model::MiniPlus => "Miyoo Mini Plus",
            Model::Mini => "Miyoo Mini",
            Model::Flip => "Miyoo Flip",
        }
    }

    /// The folder of the SD card that holds the stock MainUI: the name
    /// `CUSTOMER_DIR` gives in `/customer/main`.
    pub fn customer_folder(self) -> &'static str {
        match self {
            Model::MiniFlip => "miyoo285",
            Model::MiniPlus => "miyoo354",
            Model::Mini => "miyoo",
            Model::Flip => "miyoo355",
        }
    }

    /// The model whose stock MainUI folder is `folder`.
    pub fn from_customer_folder(folder: &str) -> Option<Model> {
        [Model::MiniFlip, Model::MiniPlus, Model::Mini, Model::Flip]
            .into_iter()
            .find(|m| m.customer_folder() == folder)
    }

    /// The native resolution and the size of the panel.
    pub fn panel(self) -> Panel {
        match self {
            Model::MiniFlip | Model::Mini => Panel {
                width: 752,
                height: 560,
                inches: 2.8,
            },
            Model::MiniPlus | Model::Flip => Panel {
                width: 640,
                height: 480,
                inches: 3.5,
            },
        }
    }
}

/// The model of this console. The folder of the stock MainUI decides it,
/// and without a folder the lid's sensor, an input device named
/// "hall wake key", tells the clamshells from the standard models. Without
/// that too, the console is taken for a Mini Flip or a Mini Plus the same way.
pub fn detect(customer_folder: Option<&str>, input_devices: &str) -> Model {
    if let Some(model) = customer_folder.and_then(Model::from_customer_folder) {
        return model;
    }
    if input_devices.contains("hall wake key") {
        Model::MiniFlip
    } else {
        Model::MiniPlus
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_folder_names_one_model() {
        assert_eq!(
            Model::from_customer_folder("miyoo285"),
            Some(Model::MiniFlip)
        );
        assert_eq!(
            Model::from_customer_folder("miyoo354"),
            Some(Model::MiniPlus)
        );
        assert_eq!(Model::from_customer_folder("miyoo"), Some(Model::Mini));
        assert_eq!(Model::from_customer_folder("miyoo355"), Some(Model::Flip));
        assert_eq!(Model::from_customer_folder("miyoo999"), None);
    }

    #[test]
    fn the_folder_decides_before_the_lid() {
        // The Mini has no lid, but the folder is the stronger hint.
        assert_eq!(detect(Some("miyoo"), "hall wake key"), Model::Mini);
        assert_eq!(detect(Some("miyoo355"), ""), Model::Flip);
    }

    #[test]
    fn without_a_folder_the_lid_decides() {
        assert_eq!(detect(None, "hall wake key"), Model::MiniFlip);
        assert_eq!(detect(None, "soc:gpio_keys"), Model::MiniPlus);
        assert_eq!(detect(Some("unknown"), ""), Model::MiniPlus);
    }

    #[test]
    fn the_panels_have_the_sizes_of_the_table() {
        assert_eq!(Model::Mini.panel(), Model::MiniFlip.panel());
        assert_eq!(Model::Flip.panel(), Model::MiniPlus.panel());
    }
}
