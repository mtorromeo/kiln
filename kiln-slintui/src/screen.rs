use std::os::fd::RawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Context;
use slint::platform::WindowAdapter;
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, RenderingRotation, RepaintBufferType,
};
use slint::{ComponentHandle, PhysicalSize};

use crate::fb::{Bgra8888, Framebuffer, Rect};
use crate::input::{self, Input, KeyState};

/// Time between two frames of an animation: about 50 frames a second.
const ANIMATION_FRAME: Duration = Duration::from_millis(20);

/// The app side of [`Screen::run`].
pub trait Driver {
    /// A descriptor that becomes readable when [`Driver::update`] has work,
    /// e.g. a [`crate::Waker`] signalled by a background thread.
    fn wake_fd(&self) -> Option<RawFd>;
    fn on_key(&mut self, code: u16, state: KeyState);
    /// Handles background events and timers. Returns true when the UI needs
    /// a [`Driver::render`].
    fn update(&mut self) -> bool;
    /// Longest the loop may sleep before [`Driver::update`] has timed work.
    fn next_update(&self) -> Duration;
    /// Pushes the app state into the Slint component.
    fn render(&mut self);
    fn done(&self) -> bool;
}

struct FbPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl slint::platform::Platform for FbPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// The Miyoo's panel is mounted upside down, so Onion renders everything
/// rotated 180°. The RG35XXSP's panel is not rotated. `ROTATION=0` or
/// `ROTATION=180` overrides the default, and so does the older
/// `MIYOO_ROTATION`.
fn rotation() -> RenderingRotation {
    let var = std::env::var("ROTATION").or_else(|_| std::env::var("MIYOO_ROTATION"));
    let rotated = match var.as_deref() {
        Ok("0") => false,
        Ok("180") => true,
        _ => cfg!(feature = "miyoo"),
    };
    if rotated {
        RenderingRotation::Rotate180
    } else {
        RenderingRotation::NoRotation
    }
}

/// The framebuffer, the buttons and the Slint window that renders to them.
pub struct Screen {
    fb: Framebuffer,
    input: Input,
    window: Rc<MinimalSoftwareWindow>,
    rotation: RenderingRotation,
}

impl Screen {
    /// Opens the devices and installs the Slint platform. Call it before
    /// creating any Slint component.
    pub fn open() -> anyhow::Result<Self> {
        let fb = Framebuffer::open("/dev/fb0").context("opening /dev/fb0")?;
        let input =
            Input::open(input::DEVICE).with_context(|| format!("opening {}", input::DEVICE))?;
        tracing::info!("fb0: {}", fb.describe());

        let rotation = rotation();
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(FbPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        Ok(Self {
            fb,
            input,
            window,
            rotation,
        })
    }

    /// Sizes the window to the framebuffer and shows `component`.
    pub fn show(&self, component: &impl ComponentHandle) -> anyhow::Result<()> {
        self.window.set_size(PhysicalSize::new(
            self.fb.width as u32,
            self.fb.height as u32,
        ));
        component.show().map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    /// Framebuffer size in pixels.
    pub fn size(&self) -> (usize, usize) {
        (self.fb.width, self.fb.height)
    }

    /// Renders and dispatches input until [`Driver::done`].
    pub fn run(&mut self, driver: &mut impl Driver) {
        let (w, h) = (self.fb.width, self.fb.height);
        let mut buffer = vec![Bgra8888::default(); w * h];
        let mut prev_dirty: Option<Rect> = None;
        let fb = &mut self.fb;
        let rotation = self.rotation;

        while !driver.done() {
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|renderer| {
                renderer.set_rendering_rotation(rotation);
                let region = renderer.render(&mut buffer, w);
                // The returned region is already in buffer coordinates (rotation applied).
                let o = region.bounding_box_origin();
                let s = region.bounding_box_size();
                let dirty = (s.width > 0 && s.height > 0).then(|| {
                    let (x, y) = (o.x.max(0) as usize, o.y.max(0) as usize);
                    Rect {
                        x,
                        y,
                        w: (s.width as usize).min(w - x),
                        h: (s.height as usize).min(h - y),
                    }
                });
                // With page flipping the back page is two frames old, so also copy
                // what changed in the previous frame.
                let copy = match (dirty, prev_dirty.filter(|_| fb.double_buffered())) {
                    (Some(a), Some(b)) => Some(a.union(b)),
                    (a, b) => a.or(b),
                };
                if let Some(rect) = copy {
                    fb.present(&buffer, rect);
                }
                prev_dirty = dirty;
            });

            // An animation draws at most one frame per ANIMATION_FRAME. A
            // scrolling title animates for as long as it is selected, and
            // drawing without a pause would keep the CPU busy.
            let timeout = if self.window.has_active_animations() {
                ANIMATION_FRAME
            } else {
                slint::platform::duration_until_next_timer_update()
                    .unwrap_or(Duration::MAX)
                    .min(driver.next_update())
                    .min(Duration::from_secs(1))
            };

            let mut changed = false;
            // poll() ignores negative descriptors.
            let wake_fd = driver.wake_fd().unwrap_or(-1);
            for (code, state) in self.input.poll(timeout, wake_fd) {
                tracing::debug!(code, ?state, "key");
                driver.on_key(code, state);
                changed = true;
            }
            changed |= driver.update();
            if changed {
                driver.render();
            }
        }
    }
}
