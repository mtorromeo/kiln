//! Emulator packages that are not installed, and installing one the way
//! Onion's Package Manager does.
//!
//! The Package Manager keeps each package in
//! `App/PackageManager/data/Emu/<package>/`, laid out like the SD card
//! (`Emu/<id>/`, `Roms/<id>/`). Installing one (`applyAllChanges` and
//! `callPackageInstaller` in Onion's `src/packageManager`) does three things:
//! 1. `script/pacman_install.sh <data dir> <package>` copies the files, keeping
//!    the `label` and `imgpath` of a config that was already there;
//! 2. `apply_singleIcon` points the config's `icon` and `iconsel` at the
//!    active icon pack;
//! 3. the package's `Emu/<id>/install.sh` runs, if there is one.
//!
//! Removing one runs the package's `uninstall.sh`, if there is one, then
//! deletes every file of the package from the SD card and the folders left
//! empty (`appUninstall`). ROMs and other files added later stay on the SD card.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value};

use crate::console::system::to_mainui_json;
use crate::paths::Paths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// Folder name in the Package Manager's data, such as
    /// "Nintendo - Virtual Boy (Beetle VB)".
    pub dir: String,
    /// Emulator id, the folder under `Emu/`.
    pub id: String,
    pub label: String,
    /// The folder under `Roms/` that the package makes, which can differ
    /// from its id: the PSX package makes `Roms/PS`.
    pub rom_folder: Option<String>,
}

impl Package {
    /// Whether the package makes the folder `Roms/<id>`.
    pub fn has_rom_folder(&self, id: &str) -> bool {
        self.rom_folder
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(id))
    }
}

/// The emulator id of a package: the first folder in its `Emu/`, which is
/// what the Package Manager takes (`getPackageMainPath`).
fn package_id(package: &Path) -> Option<String> {
    first_dir(&package.join("Emu"))
}

/// The name of the first folder in `dir`.
fn first_dir(dir: &Path) -> Option<String> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
}

/// Every emulator package in `data_dir`, in directory order.
fn all(data_dir: &Path) -> impl Iterator<Item = Package> {
    fs::read_dir(data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let dir = e.file_name().to_string_lossy().into_owned();
            if dir.starts_with('.') {
                return None;
            }
            let id = package_id(&e.path())?;
            let label = crate::finder::model::systems::emulator_name(&id)
                .map_or_else(|| dir.clone(), str::to_owned);
            let rom_folder = first_dir(&e.path().join("Roms"));
            Some(Package {
                dir,
                id,
                label,
                rom_folder,
            })
        })
}

/// The emulator packages whose `Emu/<id>` is not on the SD card, sorted by
/// name.
pub fn available(data_dir: &Path, emu_dir: &Path) -> Vec<Package> {
    let mut found: Vec<Package> = all(data_dir)
        .filter(|p| !emu_dir.join(&p.id).is_dir())
        .collect();
    found.sort_by_cached_key(|p| p.label.to_lowercase());
    found
}

/// The package that installs the emulator `id`, if the Package Manager has
/// one.
pub fn find(data_dir: &Path, id: &str) -> Option<Package> {
    all(data_dir).find(|p| p.id == id)
}

/// Installs `package`. It copies files, so it runs off the UI thread.
pub fn install(paths: &Paths, package: &Package) -> io::Result<()> {
    run(Command::new("/bin/sh")
        .arg(&paths.pacman_install)
        .arg(&paths.packages_emu)
        .arg(&package.dir))?;
    let main = paths.emu.join(&package.id);
    if !main.is_dir() {
        return Err(io::Error::other(format!(
            "{} was not created",
            main.display()
        )));
    }
    let config = main.join("config.json");
    if config.is_file() {
        let pack = icon_pack(&paths.active_icon_pack, &paths.default_icon_pack);
        if let Err(e) = apply_icon(&config, &pack) {
            tracing::warn!("{}: {e}", config.display());
        }
    }
    if main.join("install.sh").is_file() {
        run(Command::new("/bin/sh")
            .arg("-c")
            .arg("chmod a+x ./install.sh; ./install.sh")
            .current_dir(&main))?;
    }
    Ok(())
}

/// Removes `package` like the Package Manager. It deletes files, so it runs
/// off the UI thread.
pub fn uninstall(paths: &Paths, package: &Package) -> io::Result<()> {
    let main = paths.emu.join(&package.id);
    if main.join("uninstall.sh").is_file() {
        run(Command::new("/bin/sh")
            .arg("-c")
            .arg("chmod a+x ./uninstall.sh; ./uninstall.sh")
            .current_dir(&main))?;
    }
    remove_files(&paths.packages_emu.join(&package.dir), &paths.sdcard);
    Ok(())
}

/// Onion's `appUninstall`: for every entry of the package folder `src`,
/// deletes the file at the same place under `dest`, and removes the folders
/// that end up empty. Failures are ignored, as there.
fn remove_files(src: &Path, dest: &Path) {
    for e in fs::read_dir(src).into_iter().flatten().flatten() {
        let target = dest.join(e.file_name());
        if target.is_file() {
            let _ = fs::remove_file(&target);
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            remove_files(&e.path(), &target);
        }
        if target.is_dir() {
            let _ = fs::remove_dir(&target);
        }
    }
}

fn run(cmd: &mut Command) -> io::Result<()> {
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{cmd:?}: {status}")))
    }
}

/// The folder named in `active_icon_pack`, read as is like Onion's
/// `file_read`, or the default pack when that is not a folder.
fn icon_pack(active_file: &Path, default: &Path) -> PathBuf {
    fs::read(active_file)
        .ok()
        .map(|b| PathBuf::from(String::from_utf8_lossy(&b).into_owned()))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| default.to_owned())
}

/// Onion's `_apply_singleIconFromPack` for an emulator config: the icon's
/// file name, without its extension and cut at the first `-`, is looked up
/// in `pack`. Nothing changes when the pack has no such icon.
fn apply_icon(config_path: &Path, pack: &Path) -> io::Result<()> {
    let data = fs::read(config_path)?;
    let mut config: Map<String, Value> = serde_json::from_slice(&data).map_err(io::Error::other)?;
    let Some(icon) = config.get("icon").and_then(Value::as_str) else {
        return Ok(());
    };
    let name = icon_name(icon);
    let icon_path = pack.join(format!("{name}.png"));
    if !icon_path.is_file() {
        return Ok(());
    }
    let sel_path = pack.join("sel").join(format!("{name}.png"));
    if sel_path.is_file() {
        config.insert("iconsel".into(), sel_path.to_string_lossy().into());
    } else {
        // cJSON keeps the order of the other keys; `remove` would not.
        config.shift_remove("iconsel");
    }
    config.insert("icon".into(), icon_path.to_string_lossy().into());
    fs::write(config_path, to_mainui_json(&config))
}

/// `basename`, then `file_removeExtension` (which keeps a dot followed by a
/// space or a single last character), then `str_split` at `-`.
fn icon_name(icon: &str) -> String {
    let base = icon.rsplit('/').next().unwrap_or(icon);
    let base = match base.rfind('.') {
        Some(i) => {
            let rest = &base.as_bytes()[i + 1..];
            if rest.first() != Some(&b' ') && rest.len() > 1 {
                &base[..i]
            } else {
                base
            }
        }
        None => base,
    };
    base.split('-').next().unwrap_or(base).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kiln-test-packages-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, data: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, data).expect("file");
    }

    fn package(data: &Path, dir: &str, id: &str, icon: &str) {
        package_in(data, dir, id, id, icon);
    }

    fn package_in(data: &Path, dir: &str, id: &str, roms: &str, icon: &str) {
        let config = format!(
            "{{\"label\":\"{id}\",\"icon\":\"{icon}\",\"launch\":\"launch.sh\",\
             \"rompath\":\"../../Roms/{roms}\"}}"
        );
        write(
            &data.join(dir).join("Emu").join(id).join("config.json"),
            &config,
        );
        fs::create_dir_all(data.join(dir).join("Roms").join(roms)).expect("roms");
    }

    #[test]
    fn lists_packages_not_installed() {
        let t = TempDir::new("available");
        let data = t.0.join("data/Emu");
        let emu = t.0.join("Emu");
        package(&data, "Nintendo - Virtual Boy (Beetle VB)", "VB", "");
        package(&data, "Nintendo - Game Boy (Gambatte)", "GB", "");
        package(&data, "Capcom - CPS2 (FB Alpha 2012 CPS-2)", "CPS2", "");
        package(&data, "Something New (Core)", "NEWTHING", "");
        package_in(&data, "Sony - PlayStation (PCSX ReARMed)", "PSX", "PS", "");
        fs::create_dir_all(data.join("Broken (no Emu)/Roms")).expect("broken");
        fs::create_dir_all(emu.join("GB")).expect("installed");

        let found = available(&data, &emu);
        let got: Vec<_> = found
            .iter()
            .map(|p| (p.id.as_str(), p.label.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("CPS2", "Capcom - CPS2"),
                ("VB", "Nintendo - Virtual Boy"),
                ("NEWTHING", "Something New (Core)"),
                ("PSX", "Sony - PlayStation"),
            ]
        );
        assert_eq!(found[1].dir, "Nintendo - Virtual Boy (Beetle VB)");
        assert!(found[3].has_rom_folder("ps"));
        assert!(!found[3].has_rom_folder("PSX"));
    }

    #[test]
    fn icon_names_follow_onion() {
        assert_eq!(icon_name("../../Icons/Default/cpc.png"), "cpc");
        assert_eq!(icon_name("/x/gb-color.png"), "gb");
        assert_eq!(icon_name("/x/name.p"), "name.p");
        assert_eq!(icon_name("plain"), "plain");
    }

    #[test]
    fn applies_the_icon_pack() {
        let t = TempDir::new("icon");
        let pack = t.0.join("pack");
        write(&pack.join("vb.png"), "");
        write(&pack.join("sel/vb.png"), "");
        write(&pack.join("gb.png"), "");
        let config = t.0.join("config.json");

        write(
            &config,
            r#"{"label":"VB","icon":"../../Icons/Default/vb.png","x":1}"#,
        );
        apply_icon(&config, &pack).expect("apply");
        let icon = pack.join("vb.png").to_string_lossy().into_owned();
        let sel = pack.join("sel/vb.png").to_string_lossy().into_owned();
        assert_eq!(
            fs::read_to_string(&config).expect("config"),
            format!(
                "{{\n\t\"label\":\t\"VB\",\n\t\"icon\":\t{icon:?},\n\t\"x\":\t1,\n\t\"iconsel\":\t{sel:?}\n}}"
            )
        );

        // No selected icon in the pack: iconsel goes away.
        write(
            &config,
            r#"{"icon":"gb.png","iconsel":"old.png","launch":"launch.sh","extlist":"gb"}"#,
        );
        apply_icon(&config, &pack).expect("apply");
        let v: Map<String, Value> =
            serde_json::from_slice(&fs::read(&config).expect("config")).expect("json");
        let keys: Vec<_> = v.keys().map(String::as_str).collect();
        assert_eq!(keys, ["icon", "launch", "extlist"]);

        // Not in the pack: the file stays as it was.
        let before = r#"{"icon":"nes.png"}"#;
        write(&config, before);
        apply_icon(&config, &pack).expect("apply");
        assert_eq!(fs::read_to_string(&config).expect("config"), before);
    }

    #[test]
    fn icon_pack_falls_back_to_default() {
        let t = TempDir::new("pack");
        let active = t.0.join("active_icon_pack");
        let default = t.0.join("Default");
        assert_eq!(icon_pack(&active, &default), default);
        let pack = t.0.join("Theme icons");
        fs::create_dir_all(&pack).expect("pack");
        write(&active, &pack.to_string_lossy());
        assert_eq!(icon_pack(&active, &default), pack);
        // Onion does not trim the file.
        write(&active, &format!("{}\n", pack.display()));
        assert_eq!(icon_pack(&active, &default), default);
    }

    #[cfg(feature = "miyoo")]
    #[test]
    fn install_copies_applies_icon_and_runs_installer() {
        let t = TempDir::new("install");
        let root = &t.0;
        let mut paths = crate::os::miyoo::onion::paths();
        paths.packages_emu = root.join("data/Emu");
        paths.emu = root.join("Emu");
        paths.sdcard = root.clone();
        paths.active_icon_pack = root.join("active_icon_pack");
        paths.default_icon_pack = root.join("Icons/Default");
        paths.pacman_install = root.join("pacman_install.sh");
        // Stand-in for Onion's script, which copies to /mnt/SDCARD.
        write(
            &paths.pacman_install,
            &format!("cp -rf \"$1/$2\"/* \"{}/\"\n", root.display()),
        );
        package(
            &paths.packages_emu,
            "Ports Collection",
            "PORTS",
            "../../Icons/Default/ports.png",
        );
        write(
            &paths
                .packages_emu
                .join("Ports Collection/Emu/PORTS/install.sh"),
            "touch installed\n",
        );
        write(&paths.default_icon_pack.join("ports.png"), "");

        let pkg = available(&paths.packages_emu, &paths.emu).remove(0);
        install(&paths, &pkg).expect("install");

        assert!(root.join("Roms/PORTS").is_dir());
        assert!(root.join("Emu/PORTS/installed").exists());
        let v: Value =
            serde_json::from_slice(&fs::read(root.join("Emu/PORTS/config.json")).expect("config"))
                .expect("json");
        assert_eq!(
            v["icon"],
            paths
                .default_icon_pack
                .join("ports.png")
                .to_string_lossy()
                .as_ref()
        );
        assert!(available(&paths.packages_emu, &paths.emu).is_empty());
        assert_eq!(find(&paths.packages_emu, "PORTS"), Some(pkg.clone()));
        assert_eq!(find(&paths.packages_emu, "GB"), None);

        // Removing keeps the ROMs and files that are not the package's.
        write(&root.join("Roms/PORTS/game.port"), "");
        write(
            &paths
                .packages_emu
                .join("Ports Collection/Emu/PORTS/uninstall.sh"),
            "touch ../../uninstalled\n",
        );
        fs::copy(
            paths
                .packages_emu
                .join("Ports Collection/Emu/PORTS/uninstall.sh"),
            root.join("Emu/PORTS/uninstall.sh"),
        )
        .expect("uninstall.sh");
        write(&root.join("Emu/GB/config.json"), "{}");
        uninstall(&paths, &pkg).expect("uninstall");
        assert!(root.join("uninstalled").exists());
        assert!(
            root.join("Emu/PORTS/installed").exists(),
            "not a package file"
        );
        assert!(!root.join("Emu/PORTS/config.json").exists());
        assert!(!root.join("Emu/PORTS/install.sh").exists());
        assert!(root.join("Roms/PORTS/game.port").exists());
        assert!(root.join("Emu/GB/config.json").exists());

        // With nothing else left, the folders go too.
        fs::remove_file(root.join("Emu/PORTS/installed")).expect("rm");
        fs::remove_file(root.join("Roms/PORTS/game.port")).expect("rm");
        install(&paths, &pkg).expect("install");
        fs::remove_file(root.join("Emu/PORTS/installed")).expect("rm");
        uninstall(&paths, &pkg).expect("uninstall");
        assert!(!root.join("Emu/PORTS").exists());
        assert!(!root.join("Roms/PORTS").exists());
        assert_eq!(available(&paths.packages_emu, &paths.emu), [pkg]);
    }
}
