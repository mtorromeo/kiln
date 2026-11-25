//! The shape of one system of [`super::catalog::CATALOG`] and of Kiln's own
//! systems ([`super::kiln::KILN_SYSTEMS`]).

/// One system as ScreenScraper describes it.
#[derive(Debug)]
pub struct CatalogEntry {
    /// ScreenScraper's `systemeid`. Kiln's own systems have ids from
    /// [`super::KILN_FIRST`] on.
    pub id: u32,
    /// The parent system's id, 0 for none. A child is a variant of its
    /// parent: Game Boy Color of Game Boy, CPS2 of MAME.
    pub parent: u32,
    /// ScreenScraper's type, in French: "Console", "Console Portable",
    /// "Arcade", "Ordinateur", "Machine Virtuelle" and a few more.
    pub kind: &'static str,
    pub company: &'static str,
    /// The European name, else the American one.
    pub name: &'static str,
    /// The folder names that Recalbox and RetroPie give the system.
    pub folders: &'static [&'static str],
    /// Other names of the system.
    pub common: &'static [&'static str],
    /// Lowercase file extensions, without the dot.
    pub extensions: &'static [&'static str],
}

#[allow(clippy::too_many_arguments)]
pub const fn e(
    id: u32,
    parent: u32,
    kind: &'static str,
    company: &'static str,
    name: &'static str,
    folders: &'static [&'static str],
    common: &'static [&'static str],
    extensions: &'static [&'static str],
) -> CatalogEntry {
    CatalogEntry {
        id,
        parent,
        kind,
        company,
        name,
        folders,
        common,
        extensions,
    }
}
