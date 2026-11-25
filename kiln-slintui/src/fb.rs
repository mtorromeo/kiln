//! Linux fbdev output. It maps /dev/fb0 and flips between two vertically
//! stacked pages with FBIOPAN_DISPLAY when the driver allows it.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};

/// 32-bit pixel as laid out in the Miyoo framebuffer memory (B, G, R, A).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Bgra8888 {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl TargetPixel for Bgra8888 {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let inv = (u8::MAX - c.alpha) as u16;
        self.r = (self.r as u16 * inv / 255) as u8 + c.red;
        self.g = (self.g as u16 * inv / 255) as u8 + c.green;
        self.b = (self.b as u16 * inv / 255) as u8 + c.blue;
        self.a = u8::MAX;
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            b,
            g,
            r,
            a: u8::MAX,
        }
    }
}

/// Rectangle in framebuffer pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub fn union(self, o: Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let r = (self.x + self.w).max(o.x + o.w);
        let b = (self.y + self.h).max(o.y + o.h);
        Rect {
            x,
            y,
            w: r - x,
            h: b - y,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
#[cfg(feature = "rg35xxsp")]
const FBIOPUT_VSCREENINFO: libc::c_ulong = 0x4601;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOPAN_DISPLAY: libc::c_ulong = 0x4606;

/// While the RG35XXSP's stock frontend runs, fb0 is 1280×1024 at 16 bpp and
/// the screen shows a layer of the display driver instead. Once that
/// frontend has exited, fb0 can be set to 640×480 BGRA with two pages, and
/// this sets that mode when it is not set already.
#[cfg(feature = "rg35xxsp")]
fn set_rg35xxsp_mode(fd: i32) -> io::Result<()> {
    let mut var = FbVarScreeninfo::default();
    // SAFETY: FBIOGET_VSCREENINFO writes into the matching struct.
    if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut var) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if (var.xres, var.yres, var.bits_per_pixel, var.red.offset) == (640, 480, 32, 16) {
        return Ok(());
    }
    let field = |offset| FbBitfield {
        offset,
        length: 8,
        msb_right: 0,
    };
    var.xres = 640;
    var.yres = 480;
    var.xres_virtual = 640;
    var.yres_virtual = 960;
    var.xoffset = 0;
    var.yoffset = 0;
    var.bits_per_pixel = 32;
    var.red = field(16);
    var.green = field(8);
    var.blue = field(0);
    var.transp = field(24);
    // SAFETY: var comes from FBIOGET_VSCREENINFO with the mode fields changed.
    if unsafe { libc::ioctl(fd, FBIOPUT_VSCREENINFO as _, &var) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub struct Framebuffer {
    _file: File,
    fd: i32,
    map: *mut u8,
    map_len: usize,
    var: FbVarScreeninfo,
    line_length: usize,
    pub width: usize,
    pub height: usize,
    pages: usize,
    front: usize,
}

impl Framebuffer {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();

        #[cfg(feature = "rg35xxsp")]
        set_rg35xxsp_mode(fd)?;

        let mut var = FbVarScreeninfo::default();
        // SAFETY: zeroed POD struct filled by the kernel.
        let mut fix: FbFixScreeninfo = unsafe { std::mem::zeroed() };
        // SAFETY: FBIOGET_* write into the matching, properly sized structs.
        unsafe {
            if libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut var) < 0
                || libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut fix) < 0
            {
                return Err(io::Error::last_os_error());
            }
        }

        if var.bits_per_pixel != 32
            || (var.blue.offset, var.green.offset, var.red.offset) != (0, 8, 16)
        {
            return Err(io::Error::other(format!(
                "unsupported pixel format: {} bpp, r/g/b offsets {}/{}/{}",
                var.bits_per_pixel, var.red.offset, var.green.offset, var.blue.offset
            )));
        }

        let width = var.xres as usize;
        let height = var.yres as usize;
        let line_length = fix.line_length as usize;
        let pages = if fix.ypanstep > 0 && var.yres_virtual >= 2 * var.yres {
            2
        } else {
            1
        };
        let map_len = line_length * height * pages;

        // SAFETY: maps the device memory; the size fits the virtual resolution the driver reported.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }

        let front = ((var.yoffset as usize) / height).min(pages - 1);
        Ok(Self {
            _file: file,
            fd,
            map: map as *mut u8,
            map_len,
            var,
            line_length,
            width,
            height,
            pages,
            front,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "{}x{} 32bpp, line {} bytes, {} page(s)",
            self.width, self.height, self.line_length, self.pages
        )
    }

    /// Copies `rect` from `src` (a width*height buffer) to the back page and
    /// makes it visible. With double buffering, the caller passes a rect that
    /// also covers what changed in the previous frame.
    pub fn present(&mut self, src: &[Bgra8888], rect: Rect) {
        let page = if self.pages == 2 {
            1 - self.front
        } else {
            self.front
        };
        let page_base = page * self.height * self.line_length;
        let row_bytes = rect.w * 4;
        for y in rect.y..rect.y + rect.h {
            let s = &src[y * self.width + rect.x..][..rect.w];
            let off = page_base + y * self.line_length + rect.x * 4;
            debug_assert!(off + row_bytes <= self.map_len);
            // SAFETY: rect is clipped to the screen, so off + row_bytes stays in the mapping.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    s.as_ptr() as *const u8,
                    self.map.add(off),
                    row_bytes,
                );
            }
        }
        if self.pages == 2 {
            self.var.yoffset = (page * self.height) as u32;
            self.var.xoffset = 0;
            // SAFETY: var comes from FBIOGET_VSCREENINFO, only the offsets changed.
            if unsafe { libc::ioctl(self.fd, FBIOPAN_DISPLAY as _, &self.var) } == 0 {
                self.front = page;
            }
        }
    }

    pub fn double_buffered(&self) -> bool {
        self.pages == 2
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        // SAFETY: unmapping what open() mapped.
        unsafe { libc::munmap(self.map as *mut libc::c_void, self.map_len) };
    }
}
