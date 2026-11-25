//! The settings tab of a ROM folder: its systems and the emulator that
//! starts its games, kept in the folder's own `.kiln.toml`
//! ([`crate::finder::model::sources::write_settings`]).
//!
//! A folder without its own value has the default: the systems of
//! [`crate::systems::folders::resolve`], the emulator of
//! [`crate::library::emulators::default_for`]. The emulator is a setting of the
//! folder on the Games page only; a folder inside it can have other
//! systems.

use std::path::{Path, PathBuf};

use crate::finder::model::sources;
use crate::library::emulators;
use crate::systems::folders::{Origin, RomFolder, resolve};
use crate::systems::{self, SystemId};

use super::{Action, App, Item, Kind, Page};

/// Where a value comes from, shown after it.
fn origin_label(origin: Option<Origin>) -> &'static str {
    match origin {
        Some(Origin::Settings) => tr!("set here"),
        Some(Origin::Table) => tr!("default"),
        Some(Origin::Alias) => tr!("from the folder name"),
        Some(Origin::Parent) => tr!("from the folder above"),
        None => tr!("none"),
    }
}

/// The names of `ids`, joined.
fn names(ids: &[SystemId]) -> String {
    ids.iter()
        .map(|&id| systems::name(id))
        .collect::<Vec<_>>()
        .join(", ")
}

impl App {
    /// The path of the folder `path` of the Games entry `emu` relative to
    /// a card's root: `Roms/<X>/<path>`.
    fn folder_rel(&self, emu: usize, path: &Path) -> Option<String> {
        let (e, _) = self.emulators.get(emu)?;
        let mut rel = format!("Roms/{}", e.id);
        for c in path.components() {
            rel.push('/');
            rel.push_str(&c.as_os_str().to_string_lossy());
        }
        Some(rel)
    }

    /// The systems of the folder `path` of the Games entry `emu`, and where
    /// they come from.
    fn folder_systems(&self, emu: usize, path: &Path) -> (Vec<SystemId>, Option<Origin>) {
        let Some((e, _)) = self.emulators.get(emu) else {
            return (Vec::new(), None);
        };
        let mut parts = vec![e.id.clone()];
        parts.extend(
            path.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
        );
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        match resolve(&refs, |depth| {
            sources::folder(&format!("Roms/{}", refs[..depth].join("/")))
                .systems
                .clone()
        }) {
            Some((s, o)) => (s, Some(o)),
            None => (Vec::new(), None),
        }
    }

    /// The rows of a folder's settings tab.
    pub(super) fn folder_settings_items(&self, emu: usize, path: &Path) -> Vec<Item> {
        let Some((e, _)) = self.emulators.get(emu) else {
            return Vec::new();
        };
        let (ids, origin) = self.folder_systems(emu, path);
        let systems = if ids.is_empty() {
            tr!("None").to_owned()
        } else {
            format!("{} ({})", names(&ids), origin_label(origin))
        };
        let mut items = vec![
            Item::link(
                tr!("Systems"),
                Action::Open(Page::FolderSystems {
                    emu,
                    path: path.to_path_buf(),
                }),
            )
            .value(systems),
        ];
        if path.as_os_str().is_empty() {
            let own = sources::folder(&format!("Roms/{}", e.id))
                .emulator
                .is_some();
            let label = self
                .emulator_defs
                .iter()
                .find(|d| d.id == e.emulator)
                .map_or_else(|| tr!("None").to_owned(), |d| d.label.clone());
            let value = if e.emulator.is_empty() {
                label
            } else if own {
                format!("{label} ({})", tr!("set here"))
            } else {
                format!("{label} ({})", tr!("default"))
            };
            items.push(
                Item::link(tr!("Emulator"), Action::Open(Page::FolderEmulator { emu }))
                    .value(value),
            );
        }
        items
    }

    /// The rows of [`Page::FolderSystems`]: the default, then every system
    /// by name, the chosen ones marked with their place.
    pub(super) fn folder_systems_items(&self, emu: usize, path: &Path) -> Vec<Item> {
        let Some(rel) = self.folder_rel(emu, path) else {
            return Vec::new();
        };
        let own = sources::folder(&rel).systems.clone().unwrap_or_default();
        let default = self.default_systems(emu, path);
        let auto = if default.is_empty() {
            tr!("None").to_owned()
        } else {
            names(&default)
        };
        let mut automatic = Item::new(
            Kind::Plain,
            tr!("Automatic ({systems})", systems = auto),
            Action::FolderSystemsAuto,
        );
        if own.is_empty() {
            automatic = automatic.badge(tr!("Current"), 1);
        }
        let mut all: Vec<_> = systems::all().map(|e| e.id).collect();
        all.sort_by_cached_key(|&id| systems::name(id).to_lowercase());
        let mut items = vec![automatic];
        items.extend(all.into_iter().map(|id| {
            let item = Item::new(Kind::Plain, systems::name(id), Action::FolderSystem(id));
            match own.iter().position(|&s| s == id) {
                Some(i) => item.badge((i + 1).to_string(), 1),
                None => item,
            }
        }));
        items
    }

    /// The systems the folder would have without its own `systems`.
    fn default_systems(&self, emu: usize, path: &Path) -> Vec<SystemId> {
        let Some((e, _)) = self.emulators.get(emu) else {
            return Vec::new();
        };
        let mut parts = vec![e.id.clone()];
        parts.extend(
            path.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
        );
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let inner = refs.len();
        resolve(&refs, |depth| {
            (depth != inner)
                .then(|| {
                    sources::folder(&format!("Roms/{}", refs[..depth].join("/")))
                        .systems
                        .clone()
                })
                .flatten()
        })
        .map(|(s, _)| s)
        .unwrap_or_default()
    }

    /// The rows of [`Page::FolderEmulator`]: the default, then the
    /// emulators that run the folder's systems, then the others.
    pub(super) fn folder_emulator_items(&self, emu: usize) -> Vec<Item> {
        let Some((e, _)) = self.emulators.get(emu) else {
            return Vec::new();
        };
        let own = sources::folder(&format!("Roms/{}", e.id)).emulator.clone();
        let systems = RomFolder::get(&e.id).systems();
        let default = emulators::default_for(&self.emulator_defs, &systems)
            .map_or_else(|| tr!("None").to_owned(), |d| d.label.clone());
        let mut automatic = Item::new(
            Kind::Plain,
            tr!("Automatic ({emulator})", emulator = default),
            Action::FolderEmulator(None),
        );
        if own.is_none() {
            automatic = automatic.badge(tr!("Current"), 1);
        }
        let mut items = vec![automatic];
        items.extend(
            emulators::ordered_for(&self.emulator_defs, &systems)
                .into_iter()
                .map(|d| {
                    let item = Item::new(
                        Kind::Plain,
                        &d.label,
                        Action::FolderEmulator(Some(d.id.clone())),
                    )
                    .value(d.id.clone());
                    if own.as_deref() == Some(d.id.as_str()) {
                        item.badge(tr!("Current"), 1)
                    } else {
                        item
                    }
                }),
        );
        items.extend(self.folder_package_items(&e.id, &systems));
        items
    }

    /// The emulator packages not installed that make the folder `id` or
    /// run one of `systems`, under a header. A enables one, and the
    /// folder's "Automatic" emulator is then the new `Emu/<X>`.
    #[cfg(feature = "miyoo")]
    fn folder_package_items(&self, id: &str, systems: &[SystemId]) -> Vec<Item> {
        let packages: Vec<Item> = self
            .packages
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.has_rom_folder(id)
                    || emulators::runs_any(&emulators::systems_by_name(&p.id), systems)
            })
            .map(|(i, p)| {
                let item = Item::new(Kind::Plain, &p.label, Action::Enable(i))
                    .value(format!("Emu/{}", p.id))
                    .dim(true);
                match &self.job {
                    Some(j) if j.enable && j.package.dir == p.dir => item.badge(tr!("Enabling"), 3),
                    _ => item,
                }
            })
            .collect();
        if packages.is_empty() {
            return packages;
        }
        let mut items = vec![Item::header(tr!("Not installed"))];
        items.extend(packages);
        items
    }

    /// The RG35XXSP has no Package Manager.
    #[cfg(not(feature = "miyoo"))]
    fn folder_package_items(&self, _id: &str, _systems: &[SystemId]) -> Vec<Item> {
        Vec::new()
    }

    /// The folder on a card where the `.kiln.toml` of `rel` goes: the
    /// first card that has the file, else the first that has the folder,
    /// else the boot card.
    fn settings_dir(&self, rel: &str) -> PathBuf {
        let cards = crate::paths::mounted_cards(&crate::os::card_slots());
        let dirs: Vec<PathBuf> = cards.iter().map(|c| c.join(rel)).collect();
        dirs.iter()
            .find(|d| d.join(sources::FILE).is_file())
            .or_else(|| dirs.iter().find(|d| d.is_dir()))
            .or(dirs.first())
            .cloned()
            .unwrap_or_else(|| PathBuf::from(rel))
    }

    /// Writes the folder's systems and emulator and reads the folders
    /// again.
    fn save_folder_settings(
        &mut self,
        rel: &str,
        systems: Option<&[SystemId]>,
        emulator: Option<&str>,
    ) {
        let dir = self.settings_dir(rel);
        match sources::write_settings(&dir, systems, emulator) {
            Ok(()) => {
                sources::reload(rel);
                // The games of the folder are asked again with its new
                // systems (`Record::asked_other`).
                self.forget_info_asked();
                self.refresh_games();
                self.built_for = None;
                self.rebuild();
            }
            Err(e) => {
                tracing::warn!("{}: {e:#}", dir.display());
                self.toast(tr!("Could not save the settings"));
            }
        }
    }

    /// The frame under the top one, the folder whose settings the top
    /// page changes.
    fn settings_target(&self) -> Option<(usize, PathBuf)> {
        match self.stack.last().map(|f| f.page.clone()) {
            Some(Page::FolderSystems { emu, path }) => Some((emu, path)),
            Some(Page::FolderEmulator { emu }) => Some((emu, PathBuf::new())),
            _ => None,
        }
    }

    /// A on a system of [`Page::FolderSystems`]: adds it at the end of the
    /// folder's systems, or takes it out.
    pub(super) fn toggle_folder_system(&mut self, id: SystemId) {
        let Some((emu, path)) = self.settings_target() else {
            return;
        };
        let Some(rel) = self.folder_rel(emu, &path) else {
            return;
        };
        let folder = sources::folder(&rel);
        let mut own = folder.systems.clone().unwrap_or_default();
        match own.iter().position(|&s| s == id) {
            Some(i) => {
                own.remove(i);
            }
            None => own.push(id),
        }
        let emulator = folder.emulator.clone();
        self.save_folder_settings(&rel, Some(&own), emulator.as_deref());
    }

    /// "Automatic" on [`Page::FolderSystems`]: the folder's own systems go.
    pub(super) fn auto_folder_systems(&mut self) {
        let Some((emu, path)) = self.settings_target() else {
            return;
        };
        let Some(rel) = self.folder_rel(emu, &path) else {
            return;
        };
        let emulator = sources::folder(&rel).emulator.clone();
        self.save_folder_settings(&rel, None, emulator.as_deref());
    }

    /// A on [`Page::FolderEmulator`]: the folder's emulator, or the default
    /// one for `None`.
    pub(super) fn set_folder_emulator(&mut self, id: Option<String>) {
        let Some((emu, _)) = self.settings_target() else {
            return;
        };
        let Some(rel) = self.folder_rel(emu, Path::new("")) else {
            return;
        };
        let systems = sources::folder(&rel).systems.clone();
        self.save_folder_settings(&rel, systems.as_deref(), id.as_deref());
        self.back();
    }
}
