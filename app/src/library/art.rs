//! Game images (`Imgs/<stem>.png`, `Imgs/Snaps/<stem>.png`,
//! `Imgs/Titles/<stem>.png`), decoded on a thread so that moving
//! through a list stays quick.
//!
//! A PICO-8 game without an image file can be its own image: many `.p8`
//! files are PNG carts with the wrong extension, and the picture of a PNG
//! cart is its label. The thread checks the first bytes of the file.
//!
//! Slint is built without `std`, so it cannot load files. The thread decodes
//! the PNG into RGBA bytes, and the UI thread wraps them in a Slint image.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use kiln_slintui::Waker;

/// The first bytes of every PNG file.
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Images taller than this are shrunk while decoding, to bound memory.
/// Onion's scraper makes them 360 pixels high.
const MAX_HEIGHT: u32 = 480;

/// An image as RGBA bytes.
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Decoded {
    pub fn to_slint(&self) -> slint::Image {
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        );
        slint::Image::from_rgba8(buffer)
    }
}

/// What the thread made of an image file.
pub enum Loaded {
    Image(Decoded),
    /// Neither the file nor a PNG cart in its place exists.
    Missing,
    /// The file is there but does not decode.
    Broken,
}

/// One image to decode: its file, and the game file to decode in its place
/// when the file is missing (see [`cart_candidate`]).
pub type Request = (PathBuf, Option<PathBuf>);

/// Requests go to the thread, which decodes only the images of the latest
/// one.
pub struct Loader {
    tx: mpsc::Sender<Vec<Request>>,
    rx: mpsc::Receiver<(PathBuf, Loaded)>,
}

impl Loader {
    pub fn spawn(waker: Arc<Waker>) -> std::io::Result<Self> {
        let (tx, requests) = mpsc::channel::<Vec<Request>>();
        let (done, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("art".into())
            .spawn(move || {
                while let Ok(mut request) = requests.recv() {
                    // Skip the images the selection already moved past.
                    while let Ok(newer) = requests.try_recv() {
                        request = newer;
                    }
                    for (path, cart) in request {
                        let image = load(&path, cart.as_deref());
                        if done.send((path, image)).is_err() {
                            return;
                        }
                        waker.notify();
                    }
                }
            })?;
        Ok(Self { tx, rx })
    }

    /// Decodes each image of `images`. When a file does not exist, its
    /// cart is decoded in its place if it is a PNG file (see
    /// [`cart_candidate`]). Each result comes back under its file.
    pub fn request(&self, images: Vec<Request>) {
        let _ = self.tx.send(images);
    }

    /// Finished images, oldest first.
    pub fn finished(&self) -> Vec<(PathBuf, Loaded)> {
        self.rx.try_iter().collect()
    }
}

/// The game file to try as its own image when the game has no image file:
/// a PICO-8 `.p8` file, which may be a PNG cart.
pub fn cart_candidate(rom: &Path) -> Option<PathBuf> {
    let p8 = rom
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("p8"));
    p8.then(|| rom.to_owned())
}

/// Whether the file at `path` starts with the PNG signature.
fn is_png(path: &Path) -> bool {
    let mut head = [0; 8];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == PNG_SIGNATURE)
}

/// Image `path`, or `cart` when there is no image file and `cart` is a PNG.
fn load(path: &Path, cart: Option<&Path>) -> Loaded {
    let file = if path.is_file() {
        path
    } else {
        match cart.filter(|c| is_png(c)) {
            Some(cart) => cart,
            None => return Loaded::Missing,
        }
    };
    match decode(file) {
        Ok(image) => Loaded::Image(image),
        Err(e) => {
            tracing::warn!("{}: {e}", file.display());
            Loaded::Broken
        }
    }
}

/// Decodes a PNG to RGBA, shrinking it by a whole factor when it is taller
/// than [`MAX_HEIGHT`].
pub fn decode(path: &Path) -> Result<Decoded, Box<dyn std::error::Error>> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let size = reader.output_buffer_size().ok_or("image too large")?;
    let mut buf = vec![0; size];
    let frame = reader.next_frame(&mut buf)?;
    let (w, h) = (frame.width, frame.height);
    let channels = match frame.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("indexed colours were not expanded".into()),
    };
    let step = h.div_ceil(MAX_HEIGHT).max(1);
    let (out_w, out_h) = (w / step, h / step);
    if out_w == 0 || out_h == 0 {
        return Err("empty image".into());
    }
    let mut rgba = Vec::with_capacity((out_w * out_h * 4) as usize);
    for y in 0..out_h {
        let row = &buf[(y * step) as usize * frame.line_size..];
        for x in 0..out_w {
            let p = &row[(x * step) as usize * channels..][..channels];
            let px = match channels {
                1 => [p[0], p[0], p[0], 255],
                2 => [p[0], p[0], p[0], p[1]],
                3 => [p[0], p[1], p[2], 255],
                _ => [p[0], p[1], p[2], p[3]],
            };
            rgba.extend_from_slice(&px);
        }
    }
    Ok(Decoded {
        width: out_w,
        height: out_h,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, w: u32, h: u32, color: png::ColorType, data: &[u8]) {
        let file = File::create(path).expect("file");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .expect("header")
            .write_image_data(data)
            .expect("data");
    }

    #[test]
    fn decodes_rgb_and_shrinks_tall_images() {
        let dir = std::env::temp_dir().join(format!("kiln-test-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");

        let small = dir.join("small.png");
        write_png(&small, 2, 1, png::ColorType::Rgb, &[1, 2, 3, 4, 5, 6]);
        let d = decode(&small).expect("decode");
        assert_eq!((d.width, d.height), (2, 1));
        assert_eq!(d.rgba, [1, 2, 3, 255, 4, 5, 6, 255]);

        let tall = dir.join("tall.png");
        let (w, h) = (10, 1000);
        write_png(
            &tall,
            w,
            h,
            png::ColorType::Grayscale,
            &vec![7; (w * h) as usize],
        );
        let d = decode(&tall).expect("decode");
        assert_eq!((d.width, d.height), (3, 333));
        assert_eq!(&d.rgba[..4], [7, 7, 7, 255]);

        assert!(decode(&dir.join("missing.png")).is_err());
    }

    #[test]
    fn png_carts_are_their_own_image() {
        let dir = std::env::temp_dir().join(format!("kiln-art-cart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let cart = dir.join("Celeste.p8");
        write_png(&cart, 4, 4, png::ColorType::Rgb, &[7; 48]);
        let text = dir.join("Text.p8");
        std::fs::write(&text, "pico-8 cartridge // http://www.pico-8.com\n").expect("write");
        let missing = dir.join("Imgs/Celeste.png");

        assert_eq!(cart_candidate(&cart), Some(cart.clone()));
        assert_eq!(cart_candidate(&dir.join("Game.gb")), None);
        let Loaded::Image(shown) = load(&missing, Some(&cart)) else {
            panic!("the cart is a PNG");
        };
        assert_eq!((shown.width, shown.height), (4, 4));
        assert!(matches!(load(&missing, Some(&text)), Loaded::Missing));
        assert!(matches!(load(&missing, None), Loaded::Missing));
        let broken = dir.join("Broken.png");
        std::fs::write(&broken, "not a png").expect("write");
        assert!(matches!(load(&broken, None), Loaded::Broken));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
