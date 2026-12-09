//! EGL setup on a client `wl_display`.
//!
//! smithay implements [`EGLNativeDisplay`] and [`EGLNativeSurface`] for Wayland only behind its
//! `backend_winit` feature (which transitively pulls `winit` and `smithay-client-toolkit`). This
//! module supplies both directly from the client's own `wl_display` and `WlEglSurface`, matching
//! the Wayland branch of smithay's `smithay/src/backend/egl/native.rs`.

use std::ffi::c_void;
use std::sync::Arc;

use anyhow::Context as _;
use smithay::backend::egl::context::{GlAttributes, PixelFormatRequirements};
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::egl::native::{EGLNativeDisplay, EGLNativeSurface, EGLPlatform};
use smithay::backend::egl::{ffi, wrap_egl_call_ptr, EGLContext, EGLDisplay, EGLError, EGLSurface};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::egl_platform;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy as _};
use wayland_egl::WlEglSurface;

static SURFACE_ATTRIBUTES: [ffi::egl::types::EGLint; 3] = [
    ffi::egl::RENDER_BUFFER as ffi::egl::types::EGLint,
    ffi::egl::BACK_BUFFER as ffi::egl::types::EGLint,
    ffi::egl::NONE as ffi::egl::types::EGLint,
];

/// Wrapper around [`WlEglSurface`] implementing [`EGLNativeSurface`] without `backend_winit`.
struct WaylandSurface(WlEglSurface);

// SAFETY: mirrors smithay's `EGLNativeSurface for WlEglSurface` in `backend/egl/native.rs`.
unsafe impl EGLNativeSurface for WaylandSurface {
    unsafe fn create(
        &self,
        display: &Arc<EGLDisplayHandle>,
        config_id: ffi::egl::types::EGLConfig,
    ) -> Result<*const c_void, EGLError> {
        wrap_egl_call_ptr(|| unsafe {
            ffi::egl::CreatePlatformWindowSurfaceEXT(
                display.handle,
                config_id,
                self.0.ptr() as *mut _,
                SURFACE_ATTRIBUTES.as_ptr(),
            )
        })
    }

    fn resize(&self, width: i32, height: i32, dx: i32, dy: i32) -> bool {
        self.0.resize(width, height, dx, dy);
        true
    }

    fn identifier(&self) -> Option<String> {
        Some("swayward-ui/Wayland".into())
    }
}

/// A client [`Connection`] kept alive for the lifetime of the [`EGLDisplay`].
///
/// Smithay's `EGLDisplayHandle` retains this `EGLNativeDisplay` in an `Arc` shared by the
/// display, context, and every [`EGLSurface`], and drops it only after `eglTerminate` finishes.
/// Holding an owned `Connection` clone guarantees `wl_display_disconnect` cannot run while EGL
/// still references the `wl_display`.
struct WaylandDisplay(Connection);

impl EGLNativeDisplay for WaylandDisplay {
    fn supported_platforms(&self) -> Vec<EGLPlatform<'_>> {
        let display = self.0.backend().display_ptr() as *mut c_void;
        vec![
            // https://registry.khronos.org/EGL/extensions/KHR/EGL_KHR_platform_wayland.txt
            egl_platform!(PLATFORM_WAYLAND_KHR, display, &["EGL_KHR_platform_wayland"]),
            // https://registry.khronos.org/EGL/extensions/EXT/EGL_EXT_platform_wayland.txt
            egl_platform!(PLATFORM_WAYLAND_EXT, display, &["EGL_EXT_platform_wayland"]),
        ]
    }

    fn identifier(&self) -> Option<String> {
        Some("swayward-ui/Wayland".into())
    }
}

/// The EGL display and the renderer shared by every surface.
pub struct Gpu {
    // Field order matters: the renderer (and its context) drop before the display.
    pub renderer: GlesRenderer,
    display: EGLDisplay,
}

impl Gpu {
    /// Create the EGL display, context and renderer for `conn`.
    ///
    /// Clones `conn` into the underlying `EGLDisplay` handle so the `wl_display` stays alive
    /// until the display, context, and every [`EGLSurface`] created from it have been dropped.
    pub fn new(conn: &Connection) -> anyhow::Result<Self> {
        // wayland-sys loads libwayland-egl lazily on the first `WlEglSurface::new`, which runs on
        // the first configure after `lock()`, and panics if it cannot. Check here, before locking.
        anyhow::ensure!(
            wayland_egl::is_available(),
            "libwayland-egl cannot be loaded"
        );
        // SAFETY: `WaylandDisplay` owns a clone of `conn` and is retained by smithay's
        // `EGLDisplayHandle` until after `eglTerminate`.
        let display = unsafe { EGLDisplay::new(WaylandDisplay(conn.clone())) }
            .context("error creating EGL display")?;

        let attributes = GlAttributes {
            version: (3, 0),
            profile: None,
            debug: false,
            // No frame callbacks are used (redraws are event driven); a vsynced swap would stall
            // the event loop.
            vsync: false,
        };
        let context =
            EGLContext::new_with_config(&display, attributes, PixelFormatRequirements::_8_bit())
                .or_else(|_| {
                    // Software rasterisers (llvmpipe on CI) are not "hardware accelerated".
                    let mut reqs = PixelFormatRequirements::_8_bit();
                    reqs.hardware_accelerated = None;
                    EGLContext::new_with_config(&display, attributes, reqs)
                })
                .context("error creating EGL context")?;

        // SAFETY: the context was created on this thread and is not current anywhere else.
        let renderer = unsafe { GlesRenderer::new(context) }.context("error creating renderer")?;

        Ok(Self { renderer, display })
    }

    /// Create an EGL surface for a lock surface of `width` x `height` buffer pixels.
    pub fn create_surface(
        &self,
        surface: &WlSurface,
        width: i32,
        height: i32,
    ) -> anyhow::Result<EGLSurface> {
        let wl_egl = WlEglSurface::new(surface.id(), width, height)
            .context("error creating wl_egl_window")?;
        let context = self.renderer.egl_context();
        let pixel_format = context
            .pixel_format()
            .context("EGL context has no pixel format")?;
        // SAFETY: the config comes from the renderer's context on the same display.
        let surface = unsafe {
            EGLSurface::new(
                &self.display,
                pixel_format,
                context.config_id(),
                WaylandSurface(wl_egl),
            )
        }
        .context("error creating EGL surface")?;
        // `vsync: false` above only picks a config; Mesa still defaults to swap interval 1, where
        // eglSwapBuffers waits for the previous frame callback. A lock surface on a powered-off
        // output gets none, so the next redraw would block the main thread (keyboard, auth and
        // SIGUSR1 included) until the output wakes. The interval is per surface.
        // SAFETY: main thread; the renderer binds its surface again before every draw.
        unsafe {
            context
                .make_current_with_surface(&surface)
                .context("error making the EGL surface current")?;
            if ffi::egl::SwapInterval(**self.display.get_display_handle(), 0) == ffi::egl::FALSE {
                tracing::warn!("eglSwapInterval(0) failed; a dark output may stall redraws");
            }
        }
        Ok(surface)
    }

    /// Create and drop an EGL surface on `scratch`, a fresh role-less `wl_surface`, so window
    /// surface setup fails here, before `lock()`, rather than on the first lock surface.
    pub fn check_surface(&self, scratch: &WlSurface) -> anyhow::Result<()> {
        let surface = self.create_surface(scratch, 1, 1)?;
        // SAFETY: main thread. Release the surface before dropping it.
        unsafe { self.renderer.egl_context().make_current() }
            .context("error making the EGL context current")?;
        drop(surface);
        Ok(())
    }
}
