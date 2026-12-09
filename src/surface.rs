//! One lock surface per output (or the preview window): Wayland role wrapper around
//! [`swayward_ui::canvas::WidgetCanvas`], plus `swaywardlock`-specific screencopy, reload, and
//! `cmd[]` label wiring.

use std::path::Path;

use anyhow::Context as _;
use smithay::utils::{Physical, Size};
use smithay_client_toolkit::session_lock::SessionLockSurface;
use smithay_client_toolkit::shell::xdg::window::Window;
use smithay_client_toolkit::shell::WaylandSurface as _;
use swayward_ui::canvas::{Frame, ImageSource, TextResolver, WidgetCanvas};
pub use swayward_ui::canvas::{Image, Images, OutputInfo};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_surface::WlSurface;

use crate::config::Config;
use crate::egl::Gpu;
use crate::state::LockState;

/// Per-frame values the widgets read that live outside the config: label variables and the
/// latest `cmd[]` outputs, indexed like `config.widgets`.
pub struct Dynamic<'a> {
    pub vars: crate::textvars::Vars<'a>,
    pub cmd_output: &'a [Option<String>],
    /// Which picture each `background` and `image` shows now (reload-ms, reload-cmd).
    pub reload: &'a crate::reload::Reload,
    /// Whole-screen opacity for fade-in/out, 0..1. Drawn as a black overlay at `1 - opacity`.
    pub opacity: f32,
    /// The animation clock, already advanced to this frame.
    pub clock: &'a crate::animation::Clock,
}

struct LockTextResolver<'a> {
    vars: &'a crate::textvars::Vars<'a>,
    cmd_output: &'a [Option<String>],
}

impl TextResolver for LockTextResolver<'_> {
    fn resolve_label(&mut self, index: usize, template: &str) -> String {
        // Command output is shown as is: its variables were substituted into the command before
        // it ran.
        match &self.cmd_output[index] {
            Some(out) => out.clone(),
            None if crate::textvars::Template::is_cmd(template) => String::new(),
            None => crate::textvars::substitute(template, self.vars),
        }
    }

    fn resolve_template(&mut self, template: &str) -> String {
        crate::textvars::substitute(template, self.vars)
    }
}

struct LockImageSource<'a> {
    images: &'a Images,
    reload: &'a crate::reload::Reload,
    screenshot: Option<&'a Image>,
}

impl ImageSource for LockImageSource<'_> {
    fn screenshot(&self) -> Option<&Image> {
        self.screenshot
    }

    fn configured(&self, path: &Path) -> Option<&Image> {
        self.images.get(path)
    }

    fn generation(&self, index: usize) -> u64 {
        self.reload.generation(index)
    }

    fn on_trial(&self, index: usize) -> bool {
        self.reload.on_trial(index)
    }

    fn newest(&self, index: usize) -> Option<&Image> {
        self.reload.newest(index)
    }

    fn shown(&self, index: usize) -> Option<&Image> {
        self.reload.shown(index)
    }
}

/// What the widgets are drawn into.
pub enum Role {
    /// A lock surface on a real output.
    Lock {
        lock_surface: SessionLockSurface,
        output: WlOutput,
    },
    /// `--preview`: an ordinary window standing in for one output, named for `output=` matching.
    Preview { window: Window, info: OutputInfo },
}

pub struct Surface {
    // Fields drop in declaration order: the EGL surface inside `canvas` (and its wl_egl_window)
    // and the fractional-scale/viewport objects must go before the wl_surface, which is destroyed
    // with `role`.
    pub canvas: WidgetCanvas,
    /// wp_fractional_scale + wp_viewport, when the compositor has both; must drop before the
    /// wl_surface.
    pub fractional: Option<crate::scale::PerSurface>,
    pub role: Role,
    /// A `configure` has arrived; until then there is nothing to draw into.
    pub configured: bool,
    /// `scale` came from the compositor for this surface, not from the output.
    pub scale_known: bool,
    /// The shm pool and buffer of a GL-less solid frame, kept while the compositor may read them.
    solid: Option<(
        smithay_client_toolkit::shm::slot::SlotPool,
        smithay_client_toolkit::shm::slot::Buffer,
    )>,
    /// Screenshot of this output taken before locking, for `background { screenshot }`.
    pub screenshot: Option<Image>,
}

impl Surface {
    pub fn new(role: Role) -> Self {
        Self {
            canvas: WidgetCanvas::new(),
            fractional: None,
            role,
            configured: false,
            scale_known: false,
            solid: None,
            screenshot: None,
        }
    }

    pub fn buffer_size(&self) -> Size<i32, Physical> {
        self.canvas.buffer_size()
    }

    /// Pick this output's widgets and forget cached textures. Called on configure and on scale
    /// changes.
    pub fn layout(&mut self, config: &Config, info: &OutputInfo) {
        self.canvas.layout(&config.widgets, info);
    }

    /// Create or resize the EGL surface to match the current size and scale. With no usable size
    /// the EGL surface goes, so nothing draws until a configure with one: a buffer of the old
    /// size committed against the acked configure is a protocol error, and the compositor
    /// disconnects the locker.
    pub fn ensure_egl(&mut self, gpu: Option<&Gpu>) -> anyhow::Result<()> {
        let wl = self.wl_surface().clone();
        self.canvas.ensure_egl(&wl, gpu)?;
        let size = self.buffer_size();
        match &self.fractional {
            Some(f) => {
                tracing::debug!(
                    "fractional scale: on, {} -> {}x{} buffer for {}x{}",
                    self.canvas.scale,
                    size.w,
                    size.h,
                    self.canvas.size.w,
                    self.canvas.size.h
                );
                // The buffer is in physical pixels; the viewport maps it onto the logical size.
                f.viewport
                    .set_destination(self.canvas.size.w, self.canvas.size.h);
                wl.set_buffer_scale(1);
            }
            None => {
                // Only integer scales reach here (scale_factor_changed).
                let scale = self.canvas.scale as i32;
                tracing::debug!("fractional scale: unavailable, using integer scale {scale}");
                wl.set_buffer_scale(scale);
            }
        }
        Ok(())
    }

    /// Without a GL renderer: attach one opaque `color` (B, G, R, A bytes) shm buffer covering the
    /// surface, so the session is still locked behind something. Call after `ensure_egl(None)`.
    pub fn draw_solid(
        &mut self,
        shm: &smithay_client_toolkit::shm::Shm,
        color: [u8; 4],
    ) -> anyhow::Result<()> {
        use smithay_client_toolkit::shm::slot::SlotPool;
        let size = self.buffer_size();
        let stride = size.w * 4;
        let mut pool = SlotPool::new((stride * size.h) as usize, shm).context("shm pool")?;
        let (buffer, canvas) = pool
            .create_buffer(
                size.w,
                size.h,
                stride,
                wayland_client::protocol::wl_shm::Format::Argb8888,
            )
            .context("shm buffer")?;
        for px in canvas.chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
        let surface = self.wl_surface();
        buffer.attach_to(surface).context("attach")?;
        surface.damage_buffer(0, 0, size.w, size.h);
        surface.commit();
        self.solid = Some((pool, buffer));
        self.canvas.presented = true;
        Ok(())
    }

    /// Draw a frame if anything changed. Returns true if a buffer was swapped.
    pub fn draw(
        &mut self,
        gpu: &mut Gpu,
        config: &Config,
        images: &Images,
        state: &LockState,
        dynamic: &Dynamic<'_>,
    ) -> anyhow::Result<bool> {
        let mut text = LockTextResolver {
            vars: &dynamic.vars,
            cmd_output: dynamic.cmd_output,
        };
        let img_source = LockImageSource {
            images,
            reload: dynamic.reload,
            screenshot: self.screenshot.as_ref(),
        };
        #[cfg(feature = "test-auth")]
        let force_fail_background = std::env::var_os("SWAYWARDLOCK_TEST_FAIL_BACKGROUND").is_some();
        #[cfg(not(feature = "test-auth"))]
        let force_fail_background = false;

        self.canvas.draw(
            gpu,
            Frame {
                widgets: &config.widgets,
                animations: &config.animations,
                auth: state.auth_view(),
                clock: dynamic.clock,
                opacity: dynamic.opacity,
                extra_elements: Vec::new(),
                force_fail_background,
            },
            &img_source,
            &mut text,
        )
    }

    pub fn wl_surface(&self) -> &WlSurface {
        match &self.role {
            Role::Lock { lock_surface, .. } => lock_surface.wl_surface(),
            Role::Preview { window, .. } => window.wl_surface(),
        }
    }

    pub fn output(&self) -> Option<&WlOutput> {
        match &self.role {
            Role::Lock { output, .. } => Some(output),
            Role::Preview { .. } => None,
        }
    }
}
