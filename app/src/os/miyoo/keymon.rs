//! The stock keymon's shared memory, where it keeps the settings of
//! `system.json`.
//!
//! keymon reads `system.json` once, when it starts, and copies each value
//! into a System V shared memory segment. From then on its keys work from
//! the segment: VOL+ adds one to the volume it finds there, writes the
//! result back and saves `system.json`. The stock MainUI changes a setting
//! by writing the segment through `libshmvar.so` (`SetKeyShm`). Kiln has
//! to write the segment too, or the next key press starts from the old
//! value.
//!
//! The segment's key is `0x4e4f4d4b` and its size 3280 bytes. It starts
//! with glibc's process-shared `pthread_mutex_t`, 24 bytes, then one
//! 32-bit int per slot. `libshmvar.so` initialises the mutex again at
//! every attach, so it does not keep two programs apart, and musl's mutex
//! has another layout anyway. Kiln writes each int with one aligned store,
//! which is atomic on ARMv7, and does not take the mutex.

use std::io;

const KEY: libc::key_t = 0x4e4f_4d4b;
const SIZE: usize = 3280;

/// The slot of a `system.json` key, as `SetKeyShm` numbers them in the
/// stock MainUI and keymon. Slot 4 is keymon's own flag, and slot 12 is
/// not used.
fn slot(key: &str) -> Option<usize> {
    Some(match key {
        "vol" => 0,
        "brightness" => 1,
        "mute" => 3,
        "bgmvol" => 5,
        "hibernate" => 6,
        "lumination" => 8,
        "hue" => 9,
        "saturation" => 10,
        "contrast" => 11,
        "audiofix" => 13,
        _ => return None,
    })
}

/// The index of a slot's int in the segment, in ints. Slots 0 to 11
/// follow the mutex. Slot 13 and later start at int 818, the way
/// `SetKeyShm` stores them.
fn word(slot: usize) -> usize {
    if slot <= 11 {
        slot + 6
    } else {
        slot - 13 + 818
    }
}

/// Writes the value of a `system.json` key into keymon's segment. A key
/// with no slot does nothing. Without the segment, when keymon does not
/// run, the result is an error.
pub fn set(key: &str, value: i64) -> io::Result<()> {
    let Some(slot) = slot(key) else {
        return Ok(());
    };
    let value = i32::try_from(value).unwrap_or(0);
    // SAFETY: shmget only looks up the segment. shmat maps it, and the
    // check below turns its error value into an error. The segment is
    // SIZE bytes, word(slot) is at most int 818, and 819 ints fit in
    // 3280 bytes, so the store is inside the mapping and aligned. shmdt
    // unmaps what shmat mapped.
    unsafe {
        let id = libc::shmget(KEY, SIZE, 0);
        if id < 0 {
            return Err(io::Error::last_os_error());
        }
        let base = libc::shmat(id, std::ptr::null(), 0);
        if base as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let ints = base.cast::<i32>();
        std::ptr::write_volatile(ints.add(word(slot)), value);
        libc::shmdt(base);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_match_set_key_shm() {
        assert_eq!(word(slot("vol").unwrap()), 6);
        assert_eq!(word(slot("contrast").unwrap()), 17);
        assert_eq!(word(slot("audiofix").unwrap()), 818);
        assert!((word(13) + 1) * 4 <= SIZE);
        assert_eq!(slot("language"), None);
    }
}
