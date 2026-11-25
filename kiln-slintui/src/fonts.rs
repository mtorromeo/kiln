//! Fonts loaded at run time from TTF files.
//!
//! The binary has no font. The app registers its main font with [`add_main`]
//! and sets the family name it returns as the window's `default-font-family`.
//! Fonts added with [`add_fallback`] fill in the characters that the main font
//! has no glyph for: Slint asks them in the order they were added.
//!
//! Slint panics on the first text it draws if no font is registered, so an app
//! must stop before that when [`add_main`] fails for every font it has.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use slint::fontique_012::fontique::{self, Blob, FallbackKey, Script, ScriptExt};

/// Registers the font at `path` and returns the name of its family. The file
/// can be a `.ttf`, `.otf` or `.ttc`. Call it after [`crate::Screen::open`].
pub fn add_main(path: &Path) -> anyhow::Result<String> {
    let mut collection = slint::fontique_012::shared_collection();
    let families = register(&mut collection, path)?;
    collection
        .family_name(families[0])
        .map(str::to_owned)
        .with_context(|| format!("{}: the font has no family name", path.display()))
}

/// Registers the font at `path` as a fallback for every script. Call it
/// after [`crate::Screen::open`].
pub fn add_fallback(path: &Path) -> anyhow::Result<()> {
    let mut collection = slint::fontique_012::shared_collection();
    let families = register(&mut collection, path)?;
    for (script, _) in Script::all_samples() {
        collection.append_fallbacks(FallbackKey::new(*script, None), families.iter().copied());
    }
    Ok(())
}

/// Maps the file at `path` and registers its fonts. The file is mapped, not
/// read: a CJK font is several megabytes, and only the pages of the glyphs in
/// use are loaded.
fn register(
    collection: &mut fontique::Collection,
    path: &Path,
) -> anyhow::Result<Vec<fontique::FamilyId>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: the font files are not modified while the app runs. Kiln's
    // updater renames a new file over the old one, which leaves the mapped
    // file as it was. A file truncated under the mapping would make reads of
    // its pages fault.
    let map = unsafe { memmap2::Mmap::map(&file) }
        .with_context(|| format!("mapping {}", path.display()))?;
    let families: Vec<_> = collection
        .register_fonts(Blob::new(Arc::new(map)), None)
        .into_iter()
        .map(|(family, _)| family)
        .collect();
    anyhow::ensure!(
        !families.is_empty(),
        "{}: no font in the file",
        path.display()
    );
    Ok(families)
}
