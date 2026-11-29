pub mod apps;
pub mod art;
pub mod emulators;
pub mod favourites;
pub mod games;
pub mod packages;
pub mod removal;
#[cfg_attr(
    all(feature = "rg35xxsp", not(test)),
    expect(dead_code, reason = "Kiln does not read the RG35XXSP's Saves yet")
)]
pub mod retroarch;
pub mod saves;
pub mod savestates;
#[cfg(any(feature = "webdav", feature = "smb"))]
pub mod sync;
