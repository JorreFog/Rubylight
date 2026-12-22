//! GPU-accelerated offscreen overlay rendering for Linux KMS direct scanout (nightjar#419).
//!
//! Direct KMS scanout requires SDL's OpenGL/OpenGL ES renderer (`opengl` / `opengles2`), so the
//! GPU and its EGL context are already live on the main thread. Instead of rasterizing full-screen
//! 4K overlays (such as the Control Center) on a single CPU core with SDL's software renderer, we
//! render egui into double-buffered `SDL_TEXTUREACCESS_TARGET` textures on SDL's OpenGL renderer:
//!
//! 1. **Zero-copy GPU DMA-BUF scanout (preferred):** export both render-target textures via
//!    `EGL_MESA_image_dma_buf_export`, register them as DRM framebuffers (`Card::add_dmabuf_fb`),
//!    and validate them against the overlay plane with `ATOMIC_TEST_ONLY`. Overlay repaints cost
//!    only a GPU draw + `glFlush()` + atomic `FB_ID` flip with zero CPU pixel copies.
//! 2. **GPU draw + dirty-rect readback (fallback):** if EGL DMA-BUF export is unavailable or the
//!    overlay plane refuses the exported format/modifier, still rasterize on the GPU and copy only
//!    the painted `DirtyRect` via `SDL_RenderReadPixels` into the ARGB8888 dumb buffers.
//! 3. **Software canvas (final fallback):** if creating GPU render targets fails, `Scanout` keeps
//!    its existing `SDL_CreateSoftwareRenderer` path.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use sdl3_sys::everything::*;

use super::super::kms_overlay::{DirtyRect, OverlayBuffers, sync_overlay_cropped_rect};
use crate::kms::drm::{Card, Framebuffer};
use crate::kms::plan;

const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_NONE: i32 = 0x3038;
const EGL_GL_TEXTURE_2D_KHR: u32 = 0x30B1;
const EGL_GL_TEXTURE_LEVEL_KHR: i32 = 0x30BC;
const GL_TEXTURE_2D: i64 = 0x0DE1;

const ABGR8888: u32 = plan::fourcc(b"AB24");
const RGBA8888: u32 = plan::fourcc(b"RA24");
const BGRA8888: u32 = plan::fourcc(b"BA24");

type EglQueryString = unsafe extern "C" fn(*mut c_void, i32) -> *const c_char;
type EglGetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
type EglCreateImage =
    unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
type EglDestroyImage = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type EglExportDmaBufQuery =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut i32, *mut i32, *mut u64) -> u32;
type EglExportDmaBuf =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut i32, *mut i32, *mut i32) -> u32;
type GlFlush = unsafe extern "system" fn();

unsafe fn load_fn<T>(pointer: SDL_FunctionPointer, name: &str) -> Result<T, String> {
    // SAFETY: Caller guarantees `T` matches the C function pointer signature of `pointer`.
    pointer
        .map(|f| unsafe { std::mem::transmute_copy(&f) })
        .ok_or_else(|| format!("no {name}"))
}

/// Closes any valid exported DMA-BUF file descriptors on drop.
struct ExportedFds([i32; 4]);

impl Drop for ExportedFds {
    fn drop(&mut self) {
        for fd in self.0 {
            if fd >= 0 {
                // SAFETY: `fd` was returned by `eglExportDMABUFImageMESA` and is owned here.
                unsafe { libc::close(fd) };
            }
        }
    }
}

/// Whether `fourcc` carries an alpha channel suitable for blending the KMS overlay plane over video.
pub(super) fn overlay_alpha_fourcc(fourcc: u32) -> bool {
    matches!(fourcc, plan::ARGB8888 | ABGR8888 | RGBA8888 | BGRA8888)
}

/// Whether `plane` can scan out an exported GPU overlay framebuffer of `(format, modifier)`.
pub(super) fn plane_supports_gpu_overlay(
    plane: &plan::Plane,
    format: u32,
    modifier: u64,
    card_modifiers: bool,
) -> bool {
    if !overlay_alpha_fourcc(format) {
        return false;
    }
    if !(modifier == plan::MOD_INVALID || modifier == plan::MOD_LINEAR || card_modifiers) {
        return false;
    }
    plane.takes(format, modifier)
}

/// Validates and packs the plane metadata returned by `eglExportDMABUFImageQueryMESA` and
/// `eglExportDMABUFImageMESA` into a [`plan::FbLayout`] and deduplicated DMA-BUF fd slice.
///
/// Per `EGL_MESA_image_dma_buf_export`, multi-plane buffers (such as Intel CCS auxiliary planes)
/// may return `-1` for subsequent plane fds to indicate the same underlying buffer as plane 0.
#[allow(clippy::too_many_arguments)]
pub(super) fn exported_fb_layout(
    width: u32,
    height: u32,
    fourcc: i32,
    num_planes: i32,
    fds: &[i32; 4],
    strides: &[i32; 4],
    offsets: &[i32; 4],
    modifiers: &[u64; 4],
) -> Result<(plan::FbLayout, Vec<i32>), String> {
    if width == 0 || height == 0 {
        return Err("exported GPU overlay has zero size".into());
    }
    let format = u32::from_ne_bytes(fourcc.to_ne_bytes());
    if !overlay_alpha_fourcc(format) {
        return Err(format!(
            "exported GPU overlay format {} has no alpha channel",
            plan::fourcc_name(format)
        ));
    }
    if !(1..=4).contains(&num_planes) {
        return Err(format!("exported GPU overlay has {num_planes} planes"));
    }
    let count = num_planes as usize;
    if fds[0] < 0 {
        return Err("exported GPU overlay plane 0 has no DMA-BUF fd".into());
    }
    let modifier = modifiers[0];
    if modifiers[..count].iter().any(|&m| m != modifier) {
        return Err("exported GPU overlay planes have differing modifiers".into());
    }
    let mut unique_fds = Vec::with_capacity(count);
    let mut planes = Vec::with_capacity(count);
    for i in 0..count {
        let pitch = u32::try_from(strides[i])
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| {
                format!(
                    "exported GPU overlay plane {i} has invalid stride {}",
                    strides[i]
                )
            })?;
        let offset = u32::try_from(offsets[i]).map_err(|_| {
            format!(
                "exported GPU overlay plane {i} has negative offset {}",
                offsets[i]
            )
        })?;
        let object = if fds[i] < 0 {
            // Plane shares plane 0's DMA-BUF object (EGL_MESA_image_dma_buf_export).
            0
        } else {
            let idx = unique_fds.len();
            unique_fds.push(fds[i]);
            idx
        };
        planes.push(plan::FbPlane {
            object,
            offset,
            pitch,
        });
    }
    Ok((
        plan::FbLayout {
            format,
            width,
            height,
            modifier,
            planes,
        },
        unique_fds,
    ))
}

/// Double-buffered GPU render targets owned on SDL's live OpenGL/GLES2 window renderer.
pub(super) struct GpuOverlayTargets {
    renderer: *mut SDL_Renderer,
    targets: [*mut SDL_Texture; 2],
    width: u32,
    height: u32,
    gl_flush: Option<GlFlush>,
    target_bound: bool,
    /// An unchanged egui frame must repaint after an unsuccessful pass.
    pub(super) repaint_needed: bool,
}

/// Outcome of finishing a GPU-rendered KMS overlay pass on the dumb-buffer readback path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadbackOutcome {
    /// Target bound, flushed, and read back into the back dumb buffer covering this dirty rect.
    Painted(DirtyRect),
    /// Target bound and flushed with an empty clipped region: intentionally hide the plane if shown.
    Hidden,
    /// Target bind, flush, or pixel readback failed: cancel any pending flip, preserve the front
    /// plane untouched, and force a repaint on the next frame.
    Failed,
}

/// Pure decision helper for the GPU-readback overlay path, mirroring [`dmabuf_change`].
/// Checks `bound` and `flush()` before reading pixels and distinguishes intentional
/// [`ReadbackOutcome::Hidden`] from [`ReadbackOutcome::Failed`].
pub(super) fn readback_outcome(
    bound: bool,
    flush: impl FnOnce() -> bool,
    next: Option<DirtyRect>,
    read_pixels: impl FnOnce(DirtyRect) -> bool,
) -> ReadbackOutcome {
    if !bound || !flush() {
        return ReadbackOutcome::Failed;
    }
    match next {
        None => ReadbackOutcome::Hidden,
        Some(rect) => {
            if read_pixels(rect) {
                ReadbackOutcome::Painted(rect)
            } else {
                ReadbackOutcome::Failed
            }
        }
    }
}

/// Only a freshly painted back buffer may replace the front buffer.
pub(super) fn dmabuf_change(
    bound: bool,
    flush: impl FnOnce() -> bool,
    visible: bool,
    shown: bool,
) -> Option<bool> {
    if !bound || !flush() {
        return None;
    }
    (visible || shown).then_some(visible)
}

impl GpuOverlayTargets {
    /// Creates two `SDL_TEXTUREACCESS_TARGET` RGBA32 textures on `window`'s OpenGL/GLES2 renderer
    /// and clears them to transparent black so their backing GL storage is materialized.
    pub(super) fn try_open(
        window: *mut SDL_Window,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        if window.is_null() || width == 0 || height == 0 {
            return Err("no window or display size for GPU overlay".into());
        }
        // SAFETY: `window` is SDL's live window on the main thread.
        let renderer = unsafe { SDL_GetRenderer(window) };
        if renderer.is_null() {
            return Err("window has no SDL renderer".into());
        }
        let mut targets: [*mut SDL_Texture; 2] = [ptr::null_mut(); 2];
        // SAFETY: `renderer` is SDL's live OpenGL/GLES2 renderer on the main thread.
        unsafe {
            for target in &mut targets {
                let tex = SDL_CreateTexture(
                    renderer,
                    SDL_PIXELFORMAT_RGBA32,
                    SDL_TEXTUREACCESS_TARGET,
                    width as i32,
                    height as i32,
                );
                if tex.is_null() {
                    let err = crate::sdl::error();
                    for prev in targets.into_iter().filter(|p| !p.is_null()) {
                        SDL_DestroyTexture(prev);
                    }
                    return Err(format!("could not create GPU overlay texture: {err}"));
                }
                if !SDL_SetRenderTarget(renderer, tex) {
                    let err = crate::sdl::error();
                    SDL_SetRenderTarget(renderer, ptr::null_mut());
                    SDL_DestroyTexture(tex);
                    for prev in targets.into_iter().filter(|p| !p.is_null()) {
                        SDL_DestroyTexture(prev);
                    }
                    return Err(format!("could not bind GPU overlay target: {err}"));
                }
                SDL_SetRenderDrawBlendMode(renderer, SDL_BLENDMODE_NONE);
                SDL_SetRenderDrawColor(renderer, 0, 0, 0, 0);
                SDL_RenderClear(renderer);
                SDL_FlushRenderer(renderer);
                *target = tex;
            }
            SDL_SetRenderTarget(renderer, ptr::null_mut());
        }
        // SAFETY: `glFlush` is a standard GL/GLES entry point on the active context.
        let gl_flush = unsafe {
            load_fn::<GlFlush>(SDL_GL_GetProcAddress(c"glFlush".as_ptr()), "glFlush").ok()
        };
        Ok(Self {
            renderer,
            targets,
            width,
            height,
            gl_flush,
            target_bound: false,
            repaint_needed: false,
        })
    }

    pub(super) fn renderer(&self) -> *mut SDL_Renderer {
        self.renderer
    }

    pub(super) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Exports both render-target textures via `EGL_MESA_image_dma_buf_export` and imports them
    /// into `card` as KMS framebuffers for zero-copy overlay plane scanout.
    pub(super) fn export_dmabuf_fbs(
        &self,
        card: &Card,
    ) -> Result<([Framebuffer; 2], u32, u64), String> {
        if self.gl_flush.is_none() {
            return Err("GL flush unavailable for zero-copy overlay".into());
        }
        // SAFETY: runs on the main thread while SDL's EGL/GL context is current.
        unsafe {
            let display = SDL_EGL_GetCurrentDisplay();
            if display.is_null() {
                return Err("SDL OpenGL renderer has no active EGL display".into());
            }
            let get_ctx: EglGetCurrentContext = load_fn(
                SDL_EGL_GetProcAddress(c"eglGetCurrentContext".as_ptr()),
                "eglGetCurrentContext",
            )?;
            let context = get_ctx();
            if context.is_null() {
                return Err("SDL OpenGL renderer has no current EGL context".into());
            }
            let query_str: EglQueryString = load_fn(
                SDL_EGL_GetProcAddress(c"eglQueryString".as_ptr()),
                "eglQueryString",
            )?;
            let ext_ptr = query_str(display, EGL_EXTENSIONS);
            let extensions = if ext_ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ext_ptr).to_string_lossy().into_owned()
            };
            let has = |name: &str| extensions.split_ascii_whitespace().any(|e| e == name);
            if !has("EGL_MESA_image_dma_buf_export") {
                return Err("EGL lacks EGL_MESA_image_dma_buf_export".into());
            }
            if !has("EGL_KHR_gl_texture_2D_image")
                || !(has("EGL_KHR_image_base") || has("EGL_KHR_image"))
            {
                return Err("EGL lacks EGL_KHR_gl_texture_2D_image".into());
            }
            let create_image: EglCreateImage = load_fn(
                SDL_EGL_GetProcAddress(c"eglCreateImageKHR".as_ptr()),
                "eglCreateImageKHR",
            )?;
            let destroy_image: EglDestroyImage = load_fn(
                SDL_EGL_GetProcAddress(c"eglDestroyImageKHR".as_ptr()),
                "eglDestroyImageKHR",
            )?;
            let export_query: EglExportDmaBufQuery = load_fn(
                SDL_EGL_GetProcAddress(c"eglExportDMABUFImageQueryMESA".as_ptr()),
                "eglExportDMABUFImageQueryMESA",
            )?;
            let export_image: EglExportDmaBuf = load_fn(
                SDL_EGL_GetProcAddress(c"eglExportDMABUFImageMESA".as_ptr()),
                "eglExportDMABUFImageMESA",
            )?;

            let mut exported: Vec<(Framebuffer, u32, u64)> = Vec::with_capacity(2);
            for (slot, &texture) in self.targets.iter().enumerate() {
                let gl_tex = match Self::gl_texture_id(texture) {
                    Ok(id) => id,
                    Err(e) => {
                        for (fb, ..) in exported {
                            card.remove_fb(fb);
                        }
                        return Err(e);
                    }
                };
                let attribs = [EGL_GL_TEXTURE_LEVEL_KHR, 0, EGL_NONE];
                let image = create_image(
                    display,
                    context,
                    EGL_GL_TEXTURE_2D_KHR,
                    gl_tex as usize as *mut c_void,
                    attribs.as_ptr(),
                );
                if image.is_null() {
                    for (fb, ..) in exported {
                        card.remove_fb(fb);
                    }
                    return Err(format!(
                        "eglCreateImageKHR failed for overlay target {slot}"
                    ));
                }
                let mut fourcc = 0i32;
                let mut num_planes = 0i32;
                let mut modifiers = [plan::MOD_INVALID; 4];
                let query_ok = export_query(
                    display,
                    image,
                    &mut fourcc,
                    &mut num_planes,
                    ptr::null_mut(),
                ) != 0
                    && (1..=4).contains(&num_planes)
                    && export_query(
                        display,
                        image,
                        &mut fourcc,
                        &mut num_planes,
                        modifiers.as_mut_ptr(),
                    ) != 0;
                if !query_ok {
                    destroy_image(display, image);
                    for (fb, ..) in exported {
                        card.remove_fb(fb);
                    }
                    return Err(format!(
                        "eglExportDMABUFImageQueryMESA failed for overlay target {slot}"
                    ));
                }
                let mut fds = ExportedFds([-1; 4]);
                let mut strides = [0i32; 4];
                let mut offsets = [0i32; 4];
                let export_ok = export_image(
                    display,
                    image,
                    fds.0.as_mut_ptr(),
                    strides.as_mut_ptr(),
                    offsets.as_mut_ptr(),
                ) != 0;
                destroy_image(display, image);
                if !export_ok {
                    for (fb, ..) in exported {
                        card.remove_fb(fb);
                    }
                    return Err(format!(
                        "eglExportDMABUFImageMESA failed for overlay target {slot}"
                    ));
                }
                let (layout, unique_fds) = match exported_fb_layout(
                    self.width,
                    self.height,
                    fourcc,
                    num_planes,
                    &fds.0,
                    &strides,
                    &offsets,
                    &modifiers,
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        for (fb, ..) in exported {
                            card.remove_fb(fb);
                        }
                        return Err(e);
                    }
                };
                match card.add_dmabuf_fb(&layout, &unique_fds) {
                    Ok(fb) => exported.push((fb, layout.format, layout.modifier)),
                    Err(e) => {
                        for (fb, ..) in exported {
                            card.remove_fb(fb);
                        }
                        return Err(format!("KMS refused GPU overlay DMA-BUF framebuffer: {e}"));
                    }
                }
            }
            let (fb1, fmt1, mod1) = exported.pop().expect("two exported buffers");
            let (fb0, fmt0, mod0) = exported.pop().expect("two exported buffers");
            if (fmt0, mod0) != (fmt1, mod1) {
                card.remove_fb(fb0);
                card.remove_fb(fb1);
                return Err(
                    "double-buffered GPU overlay targets exported mismatched formats".into(),
                );
            }
            Ok(([fb0, fb1], fmt0, mod0))
        }
    }

    unsafe fn gl_texture_id(texture: *mut SDL_Texture) -> Result<u32, String> {
        // SAFETY: `texture` is our live SDL OpenGL/GLES2 render-target texture.
        unsafe {
            let props = SDL_GetTextureProperties(texture);
            let gl = SDL_GetNumberProperty(props, SDL_PROP_TEXTURE_OPENGL_TEXTURE_NUMBER, 0);
            if gl > 0 {
                let target =
                    SDL_GetNumberProperty(props, SDL_PROP_TEXTURE_OPENGL_TEXTURE_TARGET_NUMBER, 0);
                if target != GL_TEXTURE_2D {
                    return Err(format!(
                        "GPU overlay texture target is {target:#x}, not GL_TEXTURE_2D"
                    ));
                }
                return Ok(gl as u32);
            }
            let gles = SDL_GetNumberProperty(props, SDL_PROP_TEXTURE_OPENGLES2_TEXTURE_NUMBER, 0);
            if gles > 0 {
                return Ok(gles as u32);
            }
            Err("GPU overlay texture has no OpenGL texture name".into())
        }
    }

    /// Binds render target `slot` and clears it to transparent black before egui paints.
    pub(super) fn begin_paint(&mut self, slot: usize) -> bool {
        let target = self.targets[slot & 1];
        // A failed bind or clear invalidates this entire pass. Keep the
        // previous front buffer until a later paint succeeds.
        self.reset_render_target();
        // SAFETY: `self.renderer` and `target` are live on the main thread.
        unsafe {
            self.target_bound = SDL_SetRenderTarget(self.renderer, target);
            if self.target_bound
                && !(SDL_SetRenderDrawBlendMode(self.renderer, SDL_BLENDMODE_NONE)
                    && SDL_SetRenderDrawColor(self.renderer, 0, 0, 0, 0)
                    && SDL_RenderClear(self.renderer))
            {
                self.reset_render_target();
            }
        }
        self.target_bound
    }

    /// Flushes only a bound, cleared target. Always restore the default target.
    pub(super) fn finish_dmabuf_paint(&mut self) -> bool {
        let flushed = if let Some(flush) = self.gl_flush
            && self.target_bound
            // SAFETY: `self.renderer` is live on the main thread.
            && unsafe { SDL_FlushRenderer(self.renderer) }
        {
            // SAFETY: glFlush was loaded on this same live context.
            unsafe { flush() };
            true
        } else {
            false
        };
        self.reset_render_target();
        self.repaint_needed = !flushed;
        flushed
    }

    /// Flushes GPU overlay drawing, reads back only `bounds` into `dst`, zeros stale pixels from
    /// `prev_dst`, and restores the default render target.
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn finish_readback_paint(
        &mut self,
        bounds: Option<[i32; 4]>,
        dst: *mut u8,
        dst_pitch: usize,
        dst_width: u32,
        dst_height: u32,
        prev_dst: Option<DirtyRect>,
    ) -> ReadbackOutcome {
        let width = self.width.min(dst_width);
        let height = self.height.min(dst_height);
        let next = bounds.and_then(|b| DirtyRect::clamped(b, width, height));
        let renderer = self.renderer;
        // SAFETY: `self.renderer` is live; caller guarantees `dst` covers `dst_width` x `dst_height`.
        let outcome = readback_outcome(
            self.target_bound,
            || unsafe { SDL_FlushRenderer(renderer) },
            next,
            |rect| unsafe {
                let sdl_rect = SDL_Rect {
                    x: rect.x0 as i32,
                    y: rect.y0 as i32,
                    w: (rect.x1 - rect.x0) as i32,
                    h: (rect.y1 - rect.y0) as i32,
                };
                let raw = SDL_RenderReadPixels(renderer, &sdl_rect);
                if raw.is_null() {
                    return false;
                }
                let surface = if (*raw).format == SDL_PIXELFORMAT_ARGB8888 {
                    raw
                } else {
                    let converted = SDL_ConvertSurface(raw, SDL_PIXELFORMAT_ARGB8888);
                    SDL_DestroySurface(raw);
                    converted
                };
                if surface.is_null() {
                    return false;
                }
                let s = &*surface;
                let copied =
                    if !s.pixels.is_null() && s.w >= sdl_rect.w && s.h >= sdl_rect.h && s.pitch > 0
                    {
                        sync_overlay_cropped_rect(
                            OverlayBuffers {
                                src: s.pixels.cast::<u8>(),
                                src_pitch: s.pitch as usize,
                                dst,
                                dst_pitch,
                                width,
                                height,
                            },
                            prev_dst,
                            Some(rect),
                        );
                        true
                    } else {
                        false
                    };
                SDL_DestroySurface(surface);
                copied
            },
        );
        self.reset_render_target();
        self.repaint_needed = outcome == ReadbackOutcome::Failed;
        outcome
    }

    pub(super) fn reset_render_target(&mut self) {
        if self.target_bound {
            // SAFETY: `self.renderer` is live on the main thread.
            unsafe { SDL_SetRenderTarget(self.renderer, ptr::null_mut()) };
            self.target_bound = false;
        }
    }
}

impl Drop for GpuOverlayTargets {
    fn drop(&mut self) {
        self.reset_render_target();
        // SAFETY: textures were created on `self.renderer`, which outlives `Scanout`.
        unsafe {
            for tex in self.targets {
                if !tex.is_null() {
                    SDL_DestroyTexture(tex);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_paint_requires_a_bound_target_and_successful_flush() {
        assert_eq!(
            dmabuf_change(
                false,
                || panic!("cannot flush an unbound target"),
                true,
                true
            ),
            None
        );
        assert_eq!(dmabuf_change(true, || false, true, true), None);
        assert_eq!(dmabuf_change(true, || true, true, true), Some(true));
        assert_eq!(dmabuf_change(true, || true, false, true), Some(false));
        assert_eq!(dmabuf_change(true, || true, false, false), None);
    }

    #[test]
    fn readback_outcome_requires_bound_target_successful_flush_and_pixel_read() {
        let rect = DirtyRect {
            x0: 10,
            y0: 20,
            x1: 110,
            y1: 120,
        };
        // Unbound target fails immediately without flushing or reading pixels.
        assert_eq!(
            readback_outcome(
                false,
                || panic!("cannot flush an unbound target"),
                Some(rect),
                |_| panic!("cannot read pixels from an unbound target"),
            ),
            ReadbackOutcome::Failed
        );
        // Failed flush fails immediately without calling pixel readback (even when bounds are None).
        assert_eq!(
            readback_outcome(
                true,
                || false,
                Some(rect),
                |_| panic!("cannot read pixels after a failed flush"),
            ),
            ReadbackOutcome::Failed
        );
        assert_eq!(
            readback_outcome(
                true,
                || false,
                None,
                |_| panic!("cannot read pixels with empty bounds"),
            ),
            ReadbackOutcome::Failed
        );
        // Bound + successful flush + empty bounds intentionally hides the overlay plane.
        assert_eq!(
            readback_outcome(
                true,
                || true,
                None,
                |_| panic!("empty bounds must not read pixels"),
            ),
            ReadbackOutcome::Hidden
        );
        // Bound + successful flush + failed pixel readback fails instead of hiding.
        assert_eq!(
            readback_outcome(true, || true, Some(rect), |_| false),
            ReadbackOutcome::Failed
        );
        // Bound + successful flush + successful readback reports Painted(rect).
        assert_eq!(
            readback_outcome(
                true,
                || true,
                Some(rect),
                |r| {
                    assert_eq!(r, rect);
                    true
                }
            ),
            ReadbackOutcome::Painted(rect)
        );
    }

    fn plane_with(formats: Vec<(u32, Vec<u64>)>) -> plan::Plane {
        plan::Plane {
            id: 64,
            kind: plan::PlaneKind::Overlay,
            possible_crtcs: 1,
            formats,
            zpos: None,
            crtc_id: 0,
            color_props: false,
        }
    }

    #[test]
    fn exported_fb_layout_accepts_single_plane_and_multiplane_ccs_shared_fd() {
        let ab24 = i32::from_ne_bytes(ABGR8888.to_ne_bytes());
        let (layout, fds) = exported_fb_layout(
            3840,
            2160,
            ab24,
            1,
            &[17, -1, -1, -1],
            &[15360, 0, 0, 0],
            &[0, 0, 0, 0],
            &[plan::MOD_LINEAR, 0, 0, 0],
        )
        .expect("single-plane ABGR8888");
        assert_eq!(layout.format, ABGR8888);
        assert_eq!(layout.width, 3840);
        assert_eq!(layout.height, 2160);
        assert_eq!(layout.modifier, plan::MOD_LINEAR);
        assert_eq!(fds, vec![17]);
        assert_eq!(
            layout.planes,
            vec![plan::FbPlane {
                object: 0,
                offset: 0,
                pitch: 15360
            }]
        );

        // Intel Gen12 CCS exports 2 planes sharing plane 0's fd (plane 1 fd == -1) with a common modifier.
        let ccs_mod = 0x0100_0000_0000_0006;
        let (ccs, ccs_fds) = exported_fb_layout(
            3840,
            2160,
            ab24,
            2,
            &[19, -1, -1, -1],
            &[15360, 256, 0, 0],
            &[0, 33_554_432, 0, 0],
            &[ccs_mod, ccs_mod, 0, 0],
        )
        .expect("two-plane CCS sharing plane 0 fd");
        assert_eq!(ccs_fds, vec![19]);
        assert_eq!(ccs.modifier, ccs_mod);
        assert_eq!(
            ccs.planes,
            vec![
                plan::FbPlane {
                    object: 0,
                    offset: 0,
                    pitch: 15360
                },
                plan::FbPlane {
                    object: 0,
                    offset: 33_554_432,
                    pitch: 256
                },
            ]
        );
    }

    #[test]
    fn exported_fb_layout_rejects_opaque_formats_and_malformed_planes() {
        let xr24 = i32::from_ne_bytes(plan::XRGB8888.to_ne_bytes());
        assert!(
            exported_fb_layout(
                1920,
                1080,
                xr24,
                1,
                &[5, -1, -1, -1],
                &[7680, 0, 0, 0],
                &[0, 0, 0, 0],
                &[0; 4],
            )
            .is_err(),
            "opaque XRGB8888 must be rejected for an alpha overlay plane"
        );

        let ab24 = i32::from_ne_bytes(ABGR8888.to_ne_bytes());
        assert!(
            exported_fb_layout(
                1920,
                1080,
                ab24,
                0,
                &[5, -1, -1, -1],
                &[7680, 0, 0, 0],
                &[0; 4],
                &[0; 4]
            )
            .is_err()
        );
        assert!(
            exported_fb_layout(
                1920,
                1080,
                ab24,
                1,
                &[-1, -1, -1, -1],
                &[7680, 0, 0, 0],
                &[0; 4],
                &[0; 4]
            )
            .is_err()
        );
        assert!(
            exported_fb_layout(
                1920,
                1080,
                ab24,
                1,
                &[5, -1, -1, -1],
                &[0, 0, 0, 0],
                &[0; 4],
                &[0; 4]
            )
            .is_err()
        );
        assert!(
            exported_fb_layout(
                1920,
                1080,
                ab24,
                2,
                &[5, 6, -1, -1],
                &[7680, 256, 0, 0],
                &[0, 1024, 0, 0],
                &[1, 2, 0, 0],
            )
            .is_err(),
            "differing per-plane modifiers must be rejected"
        );
    }

    #[test]
    fn plane_supports_gpu_overlay_checks_alpha_format_and_card_modifiers() {
        let tiled = 0x0100_0000_0000_0002;
        let plane = plane_with(vec![
            (plan::ARGB8888, vec![plan::MOD_LINEAR]),
            (ABGR8888, vec![plan::MOD_LINEAR, tiled]),
            (plan::XRGB8888, vec![plan::MOD_LINEAR]),
        ]);
        assert!(plane_supports_gpu_overlay(&plane, ABGR8888, tiled, true));
        assert!(
            !plane_supports_gpu_overlay(&plane, ABGR8888, tiled, false),
            "non-linear modifier needs card modifier support"
        );
        assert!(plane_supports_gpu_overlay(
            &plane,
            ABGR8888,
            plan::MOD_LINEAR,
            false
        ));
        assert!(!plane_supports_gpu_overlay(
            &plane,
            plan::ARGB8888,
            tiled,
            true
        ));
        assert!(
            !plane_supports_gpu_overlay(&plane, plan::XRGB8888, plan::MOD_LINEAR, true),
            "opaque format is never accepted for overlay plane"
        );
    }
}
