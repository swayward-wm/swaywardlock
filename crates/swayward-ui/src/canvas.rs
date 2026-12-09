//! Role-agnostic GPU widget canvas: owns the EGL surface, `OutputDamageTracker`, cached widget
//! textures, blur/postprocess orchestration, animation state, and logical layout/bounding-rect
//! queries.
//!
//! Shared by `swaywardlock` (`ext-session-lock-v1` + `--preview`) and `swaywardgreet`
//! (`wlr-layer-shell-v1` + `--preview`). Keeps Wayland surface roles, `cmd[]` execution,
//! screencopy, and reload scheduling out of `swayward-ui`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use smithay::backend::egl::EGLSurface;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::CropRenderElement;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind as _, Color32F, Offscreen as _};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform};
use wayland_client::protocol::wl_surface::WlSurface;

use crate::animation::Clock;
use crate::config::{
    Animations, Background, Border, Color, Common, CornerRadius, HAlign, ImageWidget, InputField,
    RingIndicator, RingStyle, Shadow, TextAlign, VAlign, Widget,
};
use crate::egl::Gpu;
pub use crate::render::background::Image;
use crate::render::blur::Blur;
use crate::render::field_anim::{FieldAnim, Inputs};
use crate::render::postprocess::{PostProcess, PostProcessProgram};
use crate::render::ring::{self, Look, RingFrame};
use crate::render::ring_anim::RingAnim;
use crate::render::rotated::{RotatedTexture, RotatedTextureElement};
use crate::render::shape::{self, RoundedBox};
use crate::render::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render::texture::{TextureBuffer, TextureRenderElement};
use crate::render::{background, cairo_to_memory, text_shadow, LockElement};
use crate::state::{AuthState, AuthView};

/// Render element drawn by [`WidgetCanvas`] (and accepted via [`Frame::extra_elements`]).
pub type CanvasElement = LockElement;

/// Output identity used to match per-output widget `output=` filters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputInfo {
    pub name: Option<String>,
    pub description: Option<String>,
}

/// Decoded images, keyed by path, shared by all outputs.
#[derive(Default)]
pub struct Images(HashMap<PathBuf, Image>);

impl Images {
    pub fn get(&self, path: &Path) -> Option<&Image> {
        self.0.get(path)
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.0.contains_key(path)
    }

    pub fn insert(&mut self, path: PathBuf, image: Image) -> Option<Image> {
        self.0.insert(path, image)
    }

    pub fn remove(&mut self, path: &Path) -> Option<Image> {
        self.0.remove(path)
    }

    /// Load every static image referenced by `widgets` (`background.path` and `image.path`).
    /// Missing or unreadable images are logged and skipped so rendering can fall back to color.
    pub fn load_all(widgets: &[Widget]) -> Self {
        let mut images = HashMap::new();
        for w in widgets {
            let path = match w {
                Widget::Background(Background { path: Some(p), .. }) => Some(p),
                Widget::Image(im) => Some(&im.path),
                _ => None,
            };
            if let Some(path) = path {
                if images.contains_key(path) {
                    continue;
                }
                match Image::load(path) {
                    Ok(img) => {
                        images.insert(path.clone(), img);
                    }
                    // A missing image falls back to the colour; never refuse to render over it.
                    Err(err) => tracing::warn!("{err:#}"),
                }
            }
        }
        Self(images)
    }
}

/// Provides static or dynamically reloaded images (and optional pre-captured screenshots) to
/// [`WidgetCanvas::draw`].
///
/// [`Images`] implements this trait directly for callers that only need static configured images
/// (such as `swaywardgreet`). Callers with live reloads or screencopy (such as `swaywardlock`)
/// implement this trait to supply reload generations, provisional trials, and screenshots.
pub trait ImageSource {
    /// Screenshot of this output taken before locking, for `background { screenshot }`.
    fn screenshot(&self) -> Option<&Image> {
        None
    }

    /// Configured (static) image for a widget's `path`.
    fn configured(&self, path: &Path) -> Option<&Image>;

    /// Reload generation for widget `index`. Changing this invalidates the cached texture.
    fn generation(&self, _index: usize) -> u64 {
        0
    }

    /// Whether widget `index` is currently testing a newly reloaded picture (provisional trial,
    /// eligible for crossfade).
    fn on_trial(&self, _index: usize) -> bool {
        false
    }

    /// Newest reloaded picture for widget `index`, if any (takes precedence over `configured`).
    fn newest(&self, _index: usize) -> Option<&Image> {
        None
    }

    /// Last successfully shown reloaded picture for widget `index`, used if a trial fails after a
    /// relayout dropped the cached texture.
    fn shown(&self, _index: usize) -> Option<&Image> {
        None
    }
}

impl ImageSource for Images {
    fn configured(&self, path: &Path) -> Option<&Image> {
        self.get(path)
    }
}

/// Resolves widget text templates (`$VAR`, `cmd[...]`, greeter variables) for
/// [`WidgetCanvas::draw`].
///
/// Any `FnMut(&str) -> String` closure implements `TextResolver` directly, resolving both labels
/// and `input-field` templates with the same function. Callers that distinguish `cmd[...]` labels
/// by widget index (such as `swaywardlock`) can override [`resolve_label`](Self::resolve_label).
pub trait TextResolver {
    /// Resolve a `label` widget's text (widget index `index`, raw config `template`).
    fn resolve_label(&mut self, _index: usize, template: &str) -> String {
        self.resolve_template(template)
    }

    /// Resolve a `$VAR` template (used by `input-field` placeholder/check/fail text, and by
    /// default for labels).
    fn resolve_template(&mut self, template: &str) -> String;
}

impl<F: FnMut(&str) -> String> TextResolver for F {
    fn resolve_template(&mut self, template: &str) -> String {
        self(template)
    }
}

/// Per-frame inputs to [`WidgetCanvas::draw`].
pub struct Frame<'a> {
    /// All configured widgets (indexed by the layout chosen in [`WidgetCanvas::layout`]).
    pub widgets: &'a [Widget],
    /// Global animation settings.
    pub animations: &'a Animations,
    /// Current authentication and input state for `input-field` and `ring-indicator`.
    pub auth: AuthView<'a>,
    /// Animation clock, already advanced to this frame.
    pub clock: &'a Clock,
    /// Whole-screen opacity for fade-in/out, in `0.0..=1.0`. Drawn as a black overlay at
    /// `1.0 - opacity`.
    pub opacity: f32,
    /// Extra render elements drawn on top of all widgets (and under the whole-screen fade
    /// overlay), in back-to-front order.
    pub extra_elements: Vec<CanvasElement>,
    /// Test hook: force `background` rendering to fail (used by `swaywardlock` `test-auth`).
    pub force_fail_background: bool,
}

/// A rendered ring and the logical offset of its centre within the texture.
type RingTexture = (TextureBuffer<GlesTexture>, (f64, f64));

/// A widget's rendered texture, cached until its inputs change.
enum Cached {
    Background {
        tex: Option<TextureBuffer<GlesTexture>>,
        /// The reload generation `tex` was rendered at.
        generation: u64,
        /// The picture a reload replaced, drawn under `tex` while it fades in, and when that
        /// began (animation clock time).
        fading_from: Option<(TextureBuffer<GlesTexture>, Duration)>,
    },
    Ring(Box<RingCache>),
    /// The border box (border and shadow) and the fill box inside it, and with `rotate` both
    /// rendered into one texture, keyed by the boxes' parameters.
    Shape(Box<[RoundedBox; 2]>, Option<Rotated<[shape::Params; 2]>>),
    Label {
        /// The text last rendered; re-render when the substituted text changes.
        text: Option<String>,
        tex: Option<TextureBuffer<GlesTexture>>,
        /// With `rotate`: `tex` with a transparent border, dropped when the text changes.
        rotated: Option<Rotated<()>>,
        /// With `text-shadow`: the blurred shadow of `tex` and what it was made from; it is
        /// blurred again only when that changes, and kept across a relayout. `None` inside
        /// when the render failed (logged once, the label is drawn without a shadow).
        shadow: Option<(text_shadow::Key, Option<text_shadow::Rendered>)>,
    },
    Image {
        tex: Option<TextureBuffer<GlesTexture>>,
        /// The reload generation `tex` was rendered at.
        generation: u64,
        /// The pixel size of the picture `tex` was rendered from.
        drawn: (i32, i32),
        frame: Box<RoundedBox>,
        /// With `rotate`: picture, border and shadow in one texture, keyed by the frame.
        rotated: Option<Rotated<(shape::Params, bool)>>,
    },
    InputField(Box<FieldCache>),
}

/// A widget drawn rotated: its unrotated elements rendered once into a texture, kept until
/// `key` changes. `tex` is `None` when that render failed (logged once; the widget is skipped).
struct Rotated<K> {
    key: K,
    /// The texture and its top-left relative to the widget's unrotated top-left (logical).
    tex: Option<(RotatedTexture, Point<f64, Logical>)>,
}

/// Render state for one ring-indicator.
#[derive(Default)]
struct RingCache {
    /// The frame and (swayward style) look last rendered, and the result.
    frame: Option<RingFrame>,
    look: Option<Look>,
    tex: Option<RingTexture>,
    /// The swayward style's animations.
    anim: RingAnim,
}

/// Render state for one input field: its box, a box per dot, and the text texture.
struct FieldCache {
    body: RoundedBox,
    fill: RoundedBox,
    dots: Vec<RoundedBox>,
    hidden: RoundedBox,
    #[allow(clippy::type_complexity)]
    text: Option<(String, Color, bool, Option<TextureBuffer<GlesTexture>>)>,
    /// The dots text texture, keyed by the (colour, size) it was rendered at.
    #[allow(clippy::type_complexity)]
    dot_text: Option<((Color, f64), Option<TextureBuffer<GlesTexture>>)>,
    /// Fade, width, dots and colour animations.
    anim: FieldAnim,
}

/// Role-agnostic GPU widget canvas for one Wayland surface.
///
/// **Drop order:** callers owning a `WlSurface` (via `SessionLockSurface`, `LayerSurface`, or
/// `Window`) must declare their `WidgetCanvas` field **before** the surface role so the internal
/// `EGLSurface` and `wl_egl_window` are destroyed before the `wl_surface`.
pub struct WidgetCanvas {
    egl: Option<EGLSurface>,
    damage: Option<OutputDamageTracker>,
    /// Logical surface size from `configure`.
    pub size: Size<i32, Logical>,
    /// Fractional scale (from `wp_fractional_scale_v1`) or integer buffer scale.
    pub scale: f64,
    /// Indices into the widget slice that apply to this output, in draw order (ascending z-index).
    widgets: Vec<usize>,
    cache: Vec<Cached>,
    /// Logical bounding rectangles for laid-out widgets, as `(widget_index, rect)` in draw order.
    rects: Vec<(usize, Rectangle<f64, Logical>)>,
    /// Widget index of the first laid-out `input-field`, if any.
    input_field_index: Option<usize>,
    /// Set by `draw`: an input-field animation or a background crossfade is running (needs
    /// frames at the redraw rate).
    pub field_animating: bool,
    /// Set by `draw`: when the earliest input-field fade-out timer fires (animation clock time).
    pub field_wake: Option<Duration>,
    /// Set by `draw`: a swayward-style ring animation is running.
    pub ring_animating: bool,
    /// Set by `draw`: each widget whose new (reloaded) picture it tried, and whether it rendered.
    pub trials: Vec<(usize, bool)>,
    fallback: SolidColorBuffer,
    fade: SolidColorBuffer,
    /// A frame has been swapped onto this surface.
    pub presented: bool,
}

impl Default for WidgetCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl WidgetCanvas {
    pub fn new() -> Self {
        Self {
            egl: None,
            damage: None,
            size: Size::default(),
            scale: 1.,
            widgets: Vec::new(),
            cache: Vec::new(),
            rects: Vec::new(),
            input_field_index: None,
            field_animating: false,
            field_wake: None,
            ring_animating: false,
            trials: Vec::new(),
            fallback: SolidColorBuffer::default(),
            fade: SolidColorBuffer::default(),
            presented: false,
        }
    }

    pub fn buffer_size(&self) -> Size<i32, Physical> {
        buffer_size(self.size, self.scale)
    }

    /// True if any widget animation (input-field, background crossfade, or swayward-style ring)
    /// needs frames at the redraw rate.
    pub fn has_active_animations(&self) -> bool {
        self.field_animating || self.ring_animating
    }

    /// Earliest animation-clock time at which an input-field fade-out timer fires, if armed.
    pub fn next_wake(&self) -> Option<Duration> {
        self.field_wake
    }

    /// Drain reload trial outcomes recorded by the last [`draw`](Self::draw).
    pub fn take_trials(&mut self) -> Vec<(usize, bool)> {
        std::mem::take(&mut self.trials)
    }

    /// Logical bounding rectangle of widget `index` (index into the `widgets` slice passed to
    /// [`layout`](Self::layout)), in surface-local logical coordinates (top-left origin, y down).
    ///
    /// Populated on [`layout`](Self::layout) for widgets with statically known geometry
    /// (`background`, `ring-indicator`, `shape`, `input-field`) and updated on every
    /// [`draw`](Self::draw) with live rendered geometry (including `label` text bounds, `image`
    /// aspect ratio, and animated `input-field` width).
    pub fn widget_rect(&self, index: usize) -> Option<Rectangle<f64, Logical>> {
        self.rects
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, r)| *r)
    }

    /// Logical bounding rectangles for laid-out widgets on this canvas, as `(widget_index, rect)`
    /// pairs in draw order.
    pub fn widget_rects(&self) -> &[(usize, Rectangle<f64, Logical>)] {
        &self.rects
    }

    /// Logical bounding rectangle of the first laid-out `input-field` widget, if any.
    pub fn input_field_rect(&self) -> Option<Rectangle<f64, Logical>> {
        self.input_field_index.and_then(|i| self.widget_rect(i))
    }

    /// Pick this output's widgets and forget cached textures. Called on configure and on scale
    /// changes.
    pub fn layout(&mut self, widgets: &[Widget], info: &OutputInfo) {
        let mut chosen: Vec<usize> = Vec::new();
        let mut background = None;
        for (i, w) in widgets.iter().enumerate() {
            let applies = w
                .common()
                .output
                .as_ref()
                .is_none_or(|m| m.matches(info.name.as_deref(), info.description.as_deref()));
            if !applies {
                continue;
            }
            match w {
                // One background per output; the last match wins (spec).
                Widget::Background(_) => background = Some(i),
                _ => chosen.push(i),
            }
        }
        chosen.extend(background);
        // Stable sort keeps file order for equal z-index.
        chosen.sort_by_key(|&i| widgets[i].common().z_index);

        // A relayout (scale change) keeps a field's and a ring's running animations, so a typed
        // password does not make the field fade in again.
        let mut old_anims: HashMap<usize, FieldAnim> = HashMap::new();
        let mut old_rings: HashMap<usize, RingAnim> = HashMap::new();
        // And a label's shadow: blurring it again for a configure costs the most of any widget.
        // It is reused only if its key (text, font, shadow, scale) still matches.
        let mut old_shadows: HashMap<usize, _> = HashMap::new();
        for (i, c) in self
            .widgets
            .iter()
            .copied()
            .zip(std::mem::take(&mut self.cache))
        {
            match c {
                Cached::InputField(f) => {
                    old_anims.insert(i, f.anim);
                }
                Cached::Ring(c) => {
                    old_rings.insert(i, c.anim);
                }
                Cached::Label {
                    shadow: Some(sh), ..
                } => {
                    old_shadows.insert(i, sh);
                }
                _ => {}
            }
        }
        self.cache = chosen
            .iter()
            .map(|&i| match &widgets[i] {
                Widget::Background(_) => Cached::Background {
                    tex: None,
                    generation: 0,
                    fading_from: None,
                },
                Widget::Shape(_) => {
                    Cached::Shape(Box::new([RoundedBox::new(), RoundedBox::new()]), None)
                }
                Widget::Label(_) => Cached::Label {
                    text: None,
                    tex: None,
                    rotated: None,
                    shadow: old_shadows.remove(&i),
                },
                Widget::InputField(f) => Cached::InputField(Box::new(FieldCache {
                    body: RoundedBox::new(),
                    fill: RoundedBox::new(),
                    dots: Vec::new(),
                    hidden: RoundedBox::new(),
                    text: None,
                    dot_text: None,
                    anim: old_anims
                        .remove(&i)
                        .unwrap_or_else(|| FieldAnim::new(f.outline.gradient, f.inner_color)),
                })),
                Widget::Image(_) => Cached::Image {
                    tex: None,
                    generation: 0,
                    drawn: (0, 0),
                    frame: Box::new(RoundedBox::new()),
                    rotated: None,
                },
                Widget::RingIndicator(_) => Cached::Ring(Box::new(RingCache {
                    anim: old_rings.remove(&i).unwrap_or_default(),
                    ..RingCache::default()
                })),
            })
            .collect();

        let output = self.size.to_f64();
        self.rects.clear();
        self.input_field_index = None;
        for (&i, slot) in chosen.iter().zip(&self.cache) {
            if let Widget::InputField(_) = &widgets[i] {
                if self.input_field_index.is_none() {
                    self.input_field_index = Some(i);
                }
            }
            if let (Widget::InputField(f), Cached::InputField(c)) = (&widgets[i], slot) {
                // Do not expose a hit-test rect for a faded-out / starts-hidden input field
                // until it becomes visible in `draw`.
                if f.fade_on_empty.is_some() && c.anim.alpha() <= 0. {
                    continue;
                }
            }
            if let Some(rect) = initial_widget_rect(&widgets[i], output, self.scale) {
                self.rects.push((i, rect));
            }
        }

        self.widgets = chosen;
        self.fallback.update(output, Color32F::new(0., 0., 0., 1.));
    }

    /// Create or resize the EGL surface and damage tracker to match `self.size` and `self.scale`.
    /// With no usable size the EGL surface is dropped so nothing draws until a configure with a
    /// positive size arrives.
    ///
    /// Callers are responsible for applying `wp_viewport::set_destination` or
    /// `wl_surface::set_buffer_scale` on `wl_surface` after this succeeds.
    pub fn ensure_egl(&mut self, wl_surface: &WlSurface, gpu: Option<&Gpu>) -> anyhow::Result<()> {
        let size = self.buffer_size();
        if size.w <= 0 || size.h <= 0 {
            self.damage = None;
            self.egl = None;
            anyhow::bail!(
                "no usable size yet ({}x{} logical)",
                self.size.w,
                self.size.h
            );
        }
        let max = crate::render::max_texture_size();
        if size.w > max || size.h > max {
            tracing::warn!(
                "the output is {}x{} px, over the GPU texture limit ({max} px): the background \
                 is drawn at the limit and stretched, and nothing is drawn past {max} px",
                size.w,
                size.h
            );
        }
        match (&self.egl, gpu) {
            (Some(egl), _) => {
                egl.resize(size.w, size.h, 0, 0);
            }
            (None, Some(gpu)) => {
                self.egl = Some(gpu.create_surface(wl_surface, size.w, size.h)?);
            }
            (None, None) => {}
        }
        if gpu.is_none() {
            return Ok(());
        }
        // EGL window surfaces are y-up; smithay renders them with Flipped180, as in its winit
        // examples. Without it everything is upside down (symmetric widgets hide this).
        self.damage = Some(OutputDamageTracker::new(
            size,
            self.scale,
            Transform::Flipped180,
        ));
        Ok(())
    }

    /// Draw a frame if anything changed. Returns true if a buffer was swapped.
    pub fn draw(
        &mut self,
        gpu: &mut Gpu,
        frame: Frame<'_>,
        images: &dyn ImageSource,
        text: &mut impl TextResolver,
    ) -> anyhow::Result<bool> {
        self.trials.clear();
        let result = self.draw_inner(&mut gpu.renderer, frame, images, text);
        if result.is_err() {
            // Texture construction is provisional until the complete frame binds, renders
            // and swaps. Both draw_all and reconfigure collect these outcomes.
            for (_, ok) in &mut self.trials {
                *ok = false;
            }
        }
        result
    }

    fn draw_inner(
        &mut self,
        renderer: &mut GlesRenderer,
        frame: Frame<'_>,
        images: &dyn ImageSource,
        text_resolver: &mut impl TextResolver,
    ) -> anyhow::Result<bool> {
        let buffer = self.buffer_size();
        let (Some(egl), Some(damage)) = (self.egl.as_mut(), self.damage.as_mut()) else {
            return Ok(false);
        };
        let scale = self.scale;
        let size = self.size.to_f64();
        self.field_animating = false;
        self.field_wake = None;
        self.ring_animating = false;
        self.rects.clear();

        let mut elements: Vec<CanvasElement> = Vec::new();
        for (slot, &i) in self.cache.iter_mut().zip(&self.widgets) {
            match (&frame.widgets[i], slot) {
                (
                    Widget::Background(bg),
                    Cached::Background {
                        tex,
                        generation,
                        fading_from,
                    },
                ) => {
                    self.rects
                        .push((i, Rectangle::new(Point::from((0., 0.)), size)));
                    let wanted = images.generation(i);
                    let reloaded = *generation != wanted;
                    if tex.is_none() || reloaded {
                        *generation = wanted;
                        let force_fail = frame.force_fail_background;
                        let mut paint = |image: Option<&Image>| {
                            render_background(renderer, bg, image, buffer, scale, force_fail)
                                .map_err(|err| tracing::warn!("background: {err:#}"))
                                .ok()
                        };
                        // A widget that fails to render is skipped, never the whole frame: the
                        // fallback colour and the other widgets still reach the screen.
                        if bg.screenshot {
                            *tex = paint(images.screenshot()).or(tex.take());
                        } else {
                            let configured = bg.path.as_ref().and_then(|p| images.configured(p));
                            let trial = images.on_trial(i);
                            let painted = paint(images.newest(i).or(configured));
                            if trial {
                                self.trials.push((i, painted.is_some()));
                            }
                            match painted {
                                Some(t) => {
                                    let old = tex.replace(t);
                                    *fading_from = old
                                        .filter(|_| {
                                            trial && bg.crossfade_ms > 0 && !frame.animations.off
                                        })
                                        .map(|old| (old, frame.clock.now()));
                                }
                                // A new picture that fails to render leaves the old one up
                                // (rendered again if a relayout dropped it).
                                None if trial && tex.is_none() => {
                                    *tex = paint(images.shown(i).or(configured));
                                }
                                None => {}
                            }
                        }
                    }
                    let Some(buf) = tex.clone() else { continue };
                    let mut alpha = 1.;
                    if let Some((old, start)) = fading_from.as_ref() {
                        let elapsed = frame.clock.now().saturating_sub(*start);
                        match crossfade_alpha(elapsed, bg.crossfade_ms) {
                            Some(p) => {
                                alpha = p;
                                self.field_animating = true;
                                elements.push(CanvasElement::Texture(
                                    TextureRenderElement::from_texture_buffer(
                                        old.clone(),
                                        (0., 0.),
                                        1.,
                                        None,
                                        Some(size),
                                        Kind::Unspecified,
                                    ),
                                ));
                            }
                            None => *fading_from = None,
                        }
                    }
                    elements.push(CanvasElement::Texture(
                        TextureRenderElement::from_texture_buffer(
                            buf,
                            (0., 0.),
                            alpha,
                            None,
                            Some(size),
                            Kind::Unspecified,
                        ),
                    ));
                }
                (Widget::RingIndicator(r), Cached::Ring(c)) => {
                    let RingCache {
                        frame: ring_frame,
                        look,
                        tex,
                        anim,
                    } = &mut **c;
                    let now = RingFrame::new(r, &frame.auth);
                    let (alpha, shake) = match r.style {
                        RingStyle::Swaylock => {
                            if ring_frame.as_ref() != Some(&now) {
                                *tex =
                                    render_ring(renderer, r, &now, scale).unwrap_or_else(|err| {
                                        tracing::warn!("ring-indicator: {err:#}");
                                        None
                                    });
                                *ring_frame = Some(now);
                            }
                            (1., 0.)
                        }
                        RingStyle::Swayward => {
                            anim.update(r, &now, frame.clock, frame.animations);
                            self.ring_animating |= anim.animating();
                            // Re-render only when the drawn frame or its (quantised) look
                            // changes: a settled ring costs nothing.
                            let wanted = anim.look(r);
                            let drawn = ring_frame.clone().zip(look.clone());
                            if wanted != drawn {
                                *tex = wanted.as_ref().and_then(|(f, l)| {
                                    render_ring_look(renderer, r, f, l, scale)
                                        .map_err(|err| tracing::warn!("ring-indicator: {err:#}"))
                                        .ok()
                                });
                                (*ring_frame, *look) = wanted.unzip();
                            }
                            (anim.alpha(), anim.offset(r))
                        }
                    };
                    let d = 2. * (r.radius + r.thickness);
                    let corner = place(&r.common, Size::from((d, d)), size);
                    let nudge = ring_nudge(self.scale);
                    self.rects.push((
                        i,
                        Rectangle::new(
                            Point::from((corner.x + nudge + shake, corner.y)),
                            Size::from((d, d)),
                        ),
                    ));
                    if let Some((buf, (cx, cy))) = tex.clone() {
                        // The ring is placed as a box of its diameter; the texture can be wider
                        // (long text, swaylock's padding), so align by its anchor point.
                        let loc = Point::<f64, Logical>::from((
                            corner.x + d / 2. - cx + nudge + shake,
                            corner.y + d / 2. - cy,
                        ));
                        elements.push(CanvasElement::Texture(
                            TextureRenderElement::from_texture_buffer(
                                buf,
                                loc,
                                alpha,
                                None,
                                None,
                                Kind::Unspecified,
                            ),
                        ));
                    }
                }
                (Widget::Shape(sh), Cached::Shape(boxes, rotated)) => {
                    // hyprlock: `size` is the fill; the border goes around it, and the border's
                    // corner radius is the fill's plus the border width (as for input-field).
                    let inner = Size::from((sh.size.0.resolve(size.w), sh.size.1.resolve(size.h)));
                    let bw = sh.border.map_or(0., |b| b.width);
                    let outer = inner + Size::from((2. * bw, 2. * bw));
                    // hyprlock ignores rotate on xray shapes.
                    let angle = if sh.xray { 0. } else { sh.rotate.to_radians() };
                    // An xray shape is placed by its cut-out, the border hanging outside.
                    let loc = if sh.xray {
                        let at = place(&sh.common, inner, size);
                        Point::from((at.x - bw, at.y - bw))
                    } else if angle != 0. {
                        place_rotated_padded(&sh.common, outer, angle, size, scale)
                    } else {
                        place(&sh.common, outer, size)
                    };
                    self.rects.push((i, rotated_rect(loc, outer, angle)));
                    let outer_radius = shape::resolve_radius(
                        sh.corner_radius.map(|r| r.expanded_by(bw as f32)),
                        outer,
                    );
                    let border_params = shape::Params {
                        size: outer,
                        fill: None,
                        border: sh.border,
                        radius: Some(outer_radius),
                        shadow: sh.shadow,
                        scale,
                        alpha: 1.,
                    };
                    let fill_params = shape::Params {
                        size: inner,
                        fill: Some(sh.color),
                        border: None,
                        radius: sh.corner_radius,
                        shadow: Shadow::default(),
                        scale,
                        alpha: 1.,
                    };
                    let [border_box, fill_box] = &mut **boxes;
                    if angle != 0. {
                        let build = |r: &mut GlesRenderer, out: &mut Vec<CanvasElement>| {
                            let mut push = |e: shape::Element| out.push(e.into());
                            border_box.render(r, border_params, Point::default(), &mut push);
                            fill_box.render(r, fill_params, (bw, bw).into(), &mut push);
                        };
                        let centre = Point::from((loc.x + outer.w / 2., loc.y + outer.h / 2.));
                        elements.extend(draw_rotated(
                            rotated,
                            [border_params, fill_params],
                            renderer,
                            scale,
                            "shape",
                            build,
                            (loc, centre, angle),
                        ));
                        continue;
                    }
                    let mut push = |e: shape::Element| elements.push(e.into());
                    border_box.render(renderer, border_params, loc, &mut push);
                    if !sh.xray {
                        fill_box.render(
                            renderer,
                            fill_params,
                            (loc.x + bw, loc.y + bw).into(),
                            &mut push,
                        );
                    }
                }
                (
                    Widget::Label(l),
                    Cached::Label {
                        text,
                        tex,
                        rotated,
                        shadow,
                    },
                ) => {
                    let now = text_resolver.resolve_label(i, &l.text);
                    if text.as_deref() != Some(now.as_str()) {
                        let surface = crate::render::text::render(
                            &now, &l.font, l.color, l.align, l.markup, scale,
                        );
                        // The shadow is made from the text's alpha: a failure costs the shadow.
                        // It is blurred only when what it is made from changed.
                        let key = l.text_shadow.map(|sh| text_shadow::Key {
                            text: now.clone(),
                            font: l.font.clone(),
                            color: l.color,
                            align: l.align,
                            markup: l.markup,
                            shadow: sh,
                            scale,
                        });
                        if key.as_ref() != shadow.as_ref().map(|(k, _)| k) {
                            *shadow = match (&surface, key) {
                                (Ok(Some(s)), Some(key)) => {
                                    let r = text_shadow::render(renderer, s, &key.shadow, scale)
                                        .map_err(|err| {
                                            tracing::warn!("label: text shadow: {err:#}")
                                        })
                                        .ok();
                                    Some((key, r))
                                }
                                _ => None,
                            };
                        }
                        *tex = surface
                            .and_then(|s| s.map(|s| upload(renderer, s, scale)).transpose())
                            .unwrap_or_else(|err| {
                                tracing::warn!("label: {err:#}");
                                None
                            });
                        *text = Some(now);
                        *rotated = None;
                    }
                    // The shadow is behind the text, `pad` px out on every side, moved by the
                    // offset (positive y up, as in `position`).
                    let behind = |loc: Point<f64, Logical>, sh: &text_shadow::Rendered| {
                        let (dx, dy) = l.text_shadow.map_or((0., 0.), |s| s.offset);
                        Point::<f64, Logical>::from((loc.x - sh.pad + dx, loc.y - sh.pad - dy))
                    };
                    let shadow = shadow.as_ref().and_then(|(_, r)| r.as_ref());
                    if let (Some(buf), true) = (tex.clone(), l.rotate != 0.) {
                        // hyprlock places a rotated label by its own size, with no margin.
                        let angle = l.rotate.to_radians();
                        let ls = buf.logical_size();
                        let loc = snap(place_rotated(&l.common, ls, angle, size), scale);
                        self.rects.push((i, rotated_rect(loc, ls, angle)));
                        let centre = Point::from((loc.x + ls.w / 2., loc.y + ls.h / 2.));
                        if let Some(sh) = shadow {
                            // It turns with the text about the text's centre; the offset then
                            // moves the turned shadow on screen (pivot and corner shift alike).
                            let (dx, dy) = l.text_shadow.map_or((0., 0.), |s| s.offset);
                            elements.push(CanvasElement::Rotated(RotatedTextureElement::new(
                                sh.rot.clone(),
                                behind(loc, sh),
                                Point::from((centre.x + dx, centre.y - dy)),
                                angle,
                                scale,
                                1.,
                            )));
                        }
                        let build = |_: &mut GlesRenderer, out: &mut Vec<CanvasElement>| {
                            out.push(CanvasElement::Texture(
                                TextureRenderElement::from_texture_buffer(
                                    buf,
                                    (0., 0.),
                                    1.,
                                    None,
                                    None,
                                    Kind::Unspecified,
                                ),
                            ));
                        };
                        elements.extend(draw_rotated(
                            rotated,
                            (),
                            renderer,
                            scale,
                            "label",
                            build,
                            (loc, centre, angle),
                        ));
                    } else if let Some(buf) = tex.clone() {
                        let ls = buf.logical_size();
                        let loc = place(&l.common, ls, size);
                        self.rects.push((i, Rectangle::new(loc, ls)));
                        if let Some(sh) = shadow {
                            elements.push(CanvasElement::Texture(
                                TextureRenderElement::from_texture_buffer(
                                    sh.buf.clone(),
                                    behind(loc, sh),
                                    1.,
                                    None,
                                    None,
                                    Kind::Unspecified,
                                ),
                            ));
                        }
                        elements.push(CanvasElement::Texture(
                            TextureRenderElement::from_texture_buffer(
                                buf,
                                loc,
                                1.,
                                None,
                                None,
                                Kind::Unspecified,
                            ),
                        ));
                    }
                }
                (
                    Widget::Image(im),
                    Cached::Image {
                        tex,
                        generation,
                        drawn,
                        frame: img_frame,
                        rotated,
                    },
                ) => {
                    let wanted = images.generation(i);
                    let reloaded = *generation != wanted;
                    *generation = wanted;
                    let configured = images.configured(&im.path);
                    let newest = images.newest(i).or(configured);
                    if tex.is_none() || reloaded {
                        let trial = images.on_trial(i);
                        if trial {
                            // Upload is only the first step: the encompassing rotated texture
                            // can still fail. Keep all picture state provisional until it draws.
                            let mut candidate_rotated = None;
                            let candidate = newest.and_then(|img| {
                                let t = render_image(renderer, im, img, scale)?;
                                let (parts, rect) = draw_image(
                                    renderer,
                                    im,
                                    Some(&t),
                                    img.size(),
                                    img_frame,
                                    &mut candidate_rotated,
                                    size,
                                    scale,
                                )?;
                                Some((t, img.size(), parts, rect))
                            });
                            self.trials.push((i, candidate.is_some()));
                            if let Some((t, from, parts, rect)) = candidate {
                                *tex = Some(t);
                                *drawn = from;
                                *rotated = candidate_rotated;
                                self.rects.push((i, rect));
                                elements.extend(parts);
                                continue;
                            }
                            if tex.is_none() {
                                // Relayout dropped the old cache: rebuild the shown picture,
                                // never the candidate whose final render just failed.
                                if let Some(img) = images.shown(i).or(configured) {
                                    *tex = render_image(renderer, im, img, scale);
                                    *drawn = img.size();
                                    *rotated = None;
                                }
                            }
                        } else if let Some((t, from)) = newest.and_then(|img| {
                            Some((render_image(renderer, im, img, scale)?, img.size()))
                        }) {
                            *tex = Some(t);
                            *drawn = from;
                            *rotated = None;
                        }
                    }
                    // The size of the picture tex shows, which a failed reload keeps.
                    let from = match (tex.is_some(), newest) {
                        (true, _) => *drawn,
                        (false, Some(img)) => img.size(),
                        (false, None) => continue,
                    };
                    if let Some((parts, rect)) = draw_image(
                        renderer,
                        im,
                        tex.as_ref(),
                        from,
                        img_frame,
                        rotated,
                        size,
                        scale,
                    ) {
                        self.rects.push((i, rect));
                        elements.extend(parts);
                    }
                }
                (Widget::InputField(f), Cached::InputField(c)) => {
                    let (animating, wake, rect) = draw_input_field(
                        renderer,
                        f,
                        c,
                        frame.animations,
                        &frame.auth,
                        frame.clock,
                        text_resolver,
                        size,
                        scale,
                        &mut elements,
                    );
                    if let Some(rect) = rect {
                        self.rects.push((i, rect));
                    }
                    self.field_animating |= animating;
                    self.field_wake = match (self.field_wake, wake) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
                _ => unreachable!("cache built from the same widget list"),
            }
        }
        // Extra elements supplied by the caller (e.g. greeter pills and power bar) sit above all
        // widgets and below the whole-screen fade overlay.
        elements.extend(frame.extra_elements);
        // Elements are front to back for the damage tracker.
        elements.reverse();
        if frame.opacity < 1. {
            self.fade.update(
                size,
                Color32F::new(0., 0., 0., 1. - frame.opacity.clamp(0., 1.)),
            );
            elements.insert(
                0,
                CanvasElement::Solid(SolidColorRenderElement::from_buffer(
                    &self.fade,
                    (0., 0.),
                    1.,
                    Kind::Unspecified,
                )),
            );
        }
        elements.push(CanvasElement::Solid(SolidColorRenderElement::from_buffer(
            &self.fallback,
            (0., 0.),
            1.,
            Kind::Unspecified,
        )));

        // Age 0 means "redraw everything". The real age needs the surface current, which only
        // happens inside `bind`, and the target then borrows the surface. Lock/greeter screens
        // redraw rarely, so full redraws are fine until this shows up in a profile.
        let age = 0;
        let mut target = renderer.bind(egl)?;
        let result = damage
            .render_output(
                renderer,
                &mut target,
                age,
                &elements,
                Color32F::new(0., 0., 0., 1.),
            )
            .map_err(|e| anyhow::anyhow!("render error: {e:?}"))?;
        let damage_rects = result.damage.cloned();
        drop(target);

        match damage_rects {
            None => Ok(false),
            Some(mut rects) => {
                // EGL damage is y-up.
                let h = buffer.h;
                for r in &mut rects {
                    r.loc.y = h - r.loc.y - r.size.h;
                }
                egl.swap_buffers(Some(&mut rects)).context("swap_buffers")?;
                self.presented = true;
                Ok(true)
            }
        }
    }
}

/// Buffer size for a logical size at `scale`: rounded, as wlroots sizes a fractionally scaled
/// output (213x160 at 1.5 is 320x240, not 319x240).
pub fn buffer_size(size: Size<i32, Logical>, scale: f64) -> Size<i32, Physical> {
    size.to_f64().to_physical(scale).to_i32_round()
}

/// swaylock nudges the indicator right by `2 / scale` logical pixels (integer division, render.c
/// `subsurf_xpos`), with wl_output's integer scale, which wlroots sends rounded up. With the
/// ring's own buffer padding (`ring::render`) this keeps pixel parity at integer scales.
pub fn ring_nudge(scale: f64) -> f64 {
    f64::from(2 / scale.ceil() as i32)
}

/// Top-left corner (logical, y down) of a `size` box placed by `common`'s alignment and position.
/// Follows hyprlock's `posFromHVAlign`: the box sits against the chosen edge (or centred), then
/// moves by `position`, where positive y moves up. `none` on an axis means no edge: the position
/// alone, measured from the left / bottom as in hyprlock.
pub fn place(
    common: &Common,
    size: Size<f64, Logical>,
    output: Size<f64, Logical>,
) -> Point<f64, Logical> {
    let x = match common.halign {
        HAlign::Left | HAlign::None => 0.,
        HAlign::Center => (output.w - size.w) / 2.,
        HAlign::Right => output.w - size.w,
    };
    let y = match common.valign {
        VAlign::Top => 0.,
        VAlign::Center => (output.h - size.h) / 2.,
        VAlign::Bottom | VAlign::None => output.h - size.h,
    };
    Point::from((
        x + common.position.0.resolve(output.w),
        y - common.position.1.resolve(output.h),
    ))
}

fn rotated_bbox(size: Size<f64, Logical>, angle: f64) -> Size<f64, Logical> {
    let (cos, sin) = (angle.cos().abs(), angle.sin().abs());
    Size::from((size.w * cos + size.h * sin, size.w * sin + size.h * cos))
}

fn rotated_rect(
    loc: Point<f64, Logical>,
    size: Size<f64, Logical>,
    angle: f64,
) -> Rectangle<f64, Logical> {
    if angle == 0. {
        return Rectangle::new(loc, size);
    }
    let bbox = rotated_bbox(size, angle);
    let centre = Point::<f64, Logical>::from((loc.x + size.w / 2., loc.y + size.h / 2.));
    Rectangle::new(
        Point::from((centre.x - bbox.w / 2., centre.y - bbox.h / 2.)),
        bbox,
    )
}

/// [`place`] for a box turned `angle` radians about its centre: hyprlock's `posFromHVAlign` with
/// its rotation correction, so against an edge the turned box's bounding box touches the edge.
/// Centred and `none` axes get no correction. Returns the unrotated box's top-left.
pub fn place_rotated(
    common: &Common,
    size: Size<f64, Logical>,
    angle: f64,
    output: Size<f64, Logical>,
) -> Point<f64, Logical> {
    let mut at = place(common, size, output);
    if angle == 0. {
        return at;
    }
    let bbox = rotated_bbox(size, angle);
    // hyprlock's `rot`, per axis; negative where the bounding box is larger than the box.
    let rot = ((size.w - bbox.w) / 2., (size.h - bbox.h) / 2.);
    match common.halign {
        HAlign::Left => at.x -= rot.0,
        HAlign::Right => at.x += rot.0,
        HAlign::Center | HAlign::None => {}
    }
    // hyprlock's y is up: its top edge correction is +rot.y from the top, which is -rot.y here.
    match common.valign {
        VAlign::Top => at.y -= rot.1,
        VAlign::Bottom => at.y += rot.1,
        VAlign::Center | VAlign::None => {}
    }
    at
}

/// [`place_rotated`] for a shape or image: as in hyprlock, the box is placed with one physical
/// pixel of antialiasing margin on each side. Returns the unrotated box's top-left, without the
/// margin, on whole physical pixels.
fn place_rotated_padded(
    common: &Common,
    size: Size<f64, Logical>,
    angle: f64,
    output: Size<f64, Logical>,
    scale: f64,
) -> Point<f64, Logical> {
    let pad = 1. / scale;
    let at = place_rotated(
        common,
        size + Size::from((2. * pad, 2. * pad)),
        angle,
        output,
    );
    snap(Point::from((at.x + pad, at.y + pad)), scale)
}

/// Round a logical point to whole physical pixels (hyprlock rounds the box it draws).
fn snap(p: Point<f64, Logical>, scale: f64) -> Point<f64, Logical> {
    Point::from(((p.x * scale).round() / scale, (p.y * scale).round() / scale))
}

/// Initial logical bounding rectangle for widgets whose geometry does not depend on rendered
/// text or decoded image dimensions.
fn initial_widget_rect(
    widget: &Widget,
    output: Size<f64, Logical>,
    scale: f64,
) -> Option<Rectangle<f64, Logical>> {
    match widget {
        Widget::Background(_) => Some(Rectangle::new(Point::from((0., 0.)), output)),
        Widget::RingIndicator(r) => {
            let d = 2. * (r.radius + r.thickness);
            let corner = place(&r.common, Size::from((d, d)), output);
            let nudge = ring_nudge(scale);
            Some(Rectangle::new(
                Point::from((corner.x + nudge, corner.y)),
                Size::from((d, d)),
            ))
        }
        Widget::Shape(sh) => {
            let inner = Size::from((sh.size.0.resolve(output.w), sh.size.1.resolve(output.h)));
            let bw = sh.border.map_or(0., |b| b.width);
            let outer = inner + Size::from((2. * bw, 2. * bw));
            let angle = if sh.xray { 0. } else { sh.rotate.to_radians() };
            let loc = if sh.xray {
                let at = place(&sh.common, inner, output);
                Point::from((at.x - bw, at.y - bw))
            } else if angle != 0. {
                place_rotated_padded(&sh.common, outer, angle, output, scale)
            } else {
                place(&sh.common, outer, output)
            };
            Some(rotated_rect(loc, outer, angle))
        }
        Widget::InputField(f) => {
            let config_size = Size::from((f.size.0.resolve(output.w), f.size.1.resolve(output.h)));
            let ow = f.outline.width;
            let outer = config_size + Size::from((2. * ow, 2. * ow));
            let loc = place(&f.common, outer, output);
            Some(Rectangle::new(loc, outer))
        }
        Widget::Label(_) | Widget::Image(_) => None,
    }
}

/// Draw a widget rotated: `build` pushes its unrotated elements (back to front) relative to the
/// widget's top-left; they are rendered into a texture with a one-pixel transparent margin
/// (re-rendered only when `key` changes) and drawn at `loc`, turned `angle` radians about
/// `pivot`. A failed render is logged and skips this widget only.
fn draw_rotated<K: PartialEq>(
    cache: &mut Option<Rotated<K>>,
    key: K,
    renderer: &mut GlesRenderer,
    scale: f64,
    what: &str,
    build: impl FnOnce(&mut GlesRenderer, &mut Vec<CanvasElement>),
    (loc, pivot, angle): (Point<f64, Logical>, Point<f64, Logical>, f64),
) -> Option<CanvasElement> {
    if cache.as_ref().is_none_or(|c| c.key != key) {
        let mut parts = Vec::new();
        build(renderer, &mut parts);
        let tex = crate::render::offscreen::render_to_encompassing_texture(
            renderer,
            scale.into(),
            1,
            &parts,
        )
        .map(|(t, geo)| {
            let offset = geo.loc.to_f64().to_logical(scale);
            (RotatedTexture::new(renderer, t, scale), offset)
        })
        .map_err(|err| tracing::warn!("{what}: rotated: {err:#}"))
        .ok();
        *cache = Some(Rotated { key, tex });
    }
    let (tex, offset) = cache.as_ref()?.tex.clone()?;
    Some(CanvasElement::Rotated(RotatedTextureElement::new(
        tex,
        loc + offset,
        pivot,
        angle,
        scale,
        1.,
    )))
}

/// Build the complete image widget before a reload replaces its cached picture.
/// A failed rotated offscreen render leaves the previous picture and cache untouched.
#[allow(clippy::too_many_arguments)]
fn draw_image(
    renderer: &mut GlesRenderer,
    im: &ImageWidget,
    tex: Option<&TextureBuffer<GlesTexture>>,
    drawn: (i32, i32),
    frame: &mut RoundedBox,
    rotated: &mut Option<Rotated<(shape::Params, bool)>>,
    size: Size<f64, Logical>,
    scale: f64,
) -> Option<(Vec<CanvasElement>, Rectangle<f64, Logical>)> {
    let mut elements = Vec::new();
    let (iw, ih) = drawn;
    let inner = image_inner(im, (iw, ih));
    let bw = im.border.map_or(0., |b| b.width);
    let outer = inner + Size::from((2. * bw, 2. * bw));
    let angle = im.rotate.to_radians();
    let loc = if angle != 0. {
        place_rotated_padded(&im.common, outer, angle, size, scale)
    } else {
        place(&im.common, outer, size)
    };
    let rect = rotated_rect(loc, outer, angle);
    // hyprlock: the picture keeps `corner-radius`, the border around it gets the
    // radius plus its width (roundingForBorderBox).
    let outer_radius =
        shape::resolve_radius(im.corner_radius.map(|r| r.expanded_by(bw as f32)), outer);
    // Shadow and border behind/around the picture, via the shape renderer.
    let params = shape::Params {
        size: outer,
        fill: None,
        border: im.border,
        radius: Some(outer_radius),
        shadow: im.shadow,
        scale,
        alpha: 1.,
    };
    if angle != 0. {
        let picture = tex.cloned();
        let key = (params, picture.is_some());
        let build = |r: &mut GlesRenderer, out: &mut Vec<CanvasElement>| {
            frame.render(r, params, Point::default(), &mut |e| out.push(e.into()));
            if let Some(buf) = picture {
                out.push(CanvasElement::Texture(
                    TextureRenderElement::from_texture_buffer(
                        buf,
                        (bw, bw),
                        1.,
                        None,
                        Some(inner),
                        Kind::Unspecified,
                    ),
                ));
            }
        };
        let centre = Point::from((loc.x + outer.w / 2., loc.y + outer.h / 2.));
        elements.push(draw_rotated(
            rotated,
            key,
            renderer,
            scale,
            "image",
            build,
            (loc, centre, angle),
        )?);
        return Some((elements, rect));
    }
    frame.render(renderer, params, loc, &mut |e| elements.push(e.into()));
    if let Some(buf) = tex.cloned() {
        elements.push(CanvasElement::Texture(
            TextureRenderElement::from_texture_buffer(
                buf,
                (loc.x + bw, loc.y + bw),
                1.,
                None,
                Some(inner),
                Kind::Unspecified,
            ),
        ));
    }
    Some((elements, rect))
}

/// An `image` widget's picture area: hyprlock scales so the shorter side is `size`, keeping the
/// aspect ratio of a `w` x `h` picture.
fn image_inner(im: &ImageWidget, (w, h): (i32, i32)) -> Size<f64, Logical> {
    let k = im.size / f64::from(w.min(h).max(1));
    Size::from((f64::from(w) * k, f64::from(h) * k))
}

/// An `image` widget's picture, clipped to its corner radius, as a texture; `None` (logged) when
/// it cannot be drawn, such as over the GPU texture limit.
fn render_image(
    renderer: &mut GlesRenderer,
    im: &ImageWidget,
    img: &Image,
    scale: f64,
) -> Option<TextureBuffer<GlesTexture>> {
    let inner = image_inner(im, img.size());
    let phys = inner.to_physical_precise_round(scale);
    let radius = shape::resolve_radius(im.corner_radius, inner);
    let r = <[f32; 4]>::from(radius).map(|v| f64::from(v) * scale);
    crate::render::check_texture_size(phys.w, phys.h)
        .and_then(|()| background::render_clipped(img, phys.w, phys.h, r))
        .and_then(|s| upload(renderer, s, scale))
        .map_err(|err| tracing::warn!("image: {err:#}"))
        .ok()
}

/// The new picture's opacity `elapsed` into a crossfade of `duration_ms`, linear; `None` once it
/// is over (or there is none), when the old picture is dropped. Drawing the old picture opaque
/// and the new one at this alpha is `mix(old, new, p)` for opaque pictures.
fn crossfade_alpha(elapsed: Duration, duration_ms: u32) -> Option<f32> {
    let duration = Duration::from_millis(duration_ms.into());
    (elapsed < duration).then(|| elapsed.as_secs_f32() / duration.as_secs_f32())
}

fn render_background(
    renderer: &mut GlesRenderer,
    bg: &Background,
    image: Option<&Image>,
    phys: Size<i32, Physical>,
    scale: f64,
    force_fail: bool,
) -> anyhow::Result<TextureBuffer<GlesTexture>> {
    if force_fail {
        anyhow::bail!("forced failure (SWAYWARDLOCK_TEST_FAIL_BACKGROUND)");
    }
    // An output over the GPU texture limit gets a background at the limit, stretched over it
    // (the texture is drawn at the output's logical size).
    let max = crate::render::max_texture_size();
    let phys = Size::<i32, Physical>::from((phys.w.min(max), phys.h.min(max)));
    let mut surface = background::render(bg.color, image, bg.fit, phys.w, phys.h)?;
    background::prepare(&mut surface, bg.contrast, bg.brightness)?;
    // hyprlock dims after the blur; dimming is a uniform scale, which commutes with the linear
    // blur, so it can run here.
    background::finish(&mut surface, bg.brightness)?;
    let mem = cairo_to_memory(surface, scale)?;
    let mut buf = crate::render::upload_memory(renderer, &mem)?;

    // hyprlock: blur_passes 0 is no blur.
    if bg.blurred() {
        match Blur::new(renderer) {
            Some(mut b) => {
                let options = bg.blur.into();
                let src = buf.texture().clone();
                b.prepare_textures(
                    |fourcc, s: Size<i32, Buffer>| renderer.create_buffer(fourcc, s),
                    &src,
                    options,
                )?;
                let mut blurred = b.render(renderer, &src, options)?;
                let post = PostProcess::from_config(bg);
                if !post.is_neutral() {
                    // Vibrancy, saturation and noise. A failure costs only the post-processing.
                    match PostProcessProgram::get(renderer) {
                        Some(p) => match p.render(renderer, &blurred, &post) {
                            Ok(done) => blurred = done,
                            Err(err) => {
                                tracing::warn!("background post-processing skipped: {err:#}")
                            }
                        },
                        None => tracing::warn!("background post-processing skipped: no shader"),
                    }
                }
                buf = TextureBuffer::from_texture(
                    renderer,
                    blurred,
                    scale,
                    Transform::Normal,
                    Vec::new(),
                );
            }
            None => tracing::warn!("blur shader unavailable; drawing the background unblurred"),
        }
    }
    Ok(buf)
}

/// Draw one input field. Returns `(animating, next_wake, logical_rect)`, where `logical_rect`
/// is `None` when the field has faded out completely (`alpha <= 0`).
#[allow(clippy::too_many_arguments)]
fn draw_input_field(
    renderer: &mut GlesRenderer,
    f: &InputField,
    c: &mut FieldCache,
    animations: &Animations,
    auth: &AuthView<'_>,
    clock: &Clock,
    text_resolver: &mut impl TextResolver,
    output: Size<f64, Logical>,
    scale: f64,
    elements: &mut Vec<CanvasElement>,
) -> (bool, Option<Duration>, Option<Rectangle<f64, Logical>>) {
    use crate::render::input_field::{dot_rects, dot_size, Look};
    let fail_shown = auth.auth == AuthState::Invalid;
    let look = Look::new(f, auth, fail_shown);
    let config_size =
        Size::<f64, Logical>::from((f.size.0.resolve(output.w), f.size.1.resolve(output.h)));
    let ow = f.outline.width;

    // The text asset (placeholder, check, fail or literal visible text) first: its width sets the
    // field's target width while the field is empty or displaying literal text.
    let asset_text = look
        .asset
        .as_ref()
        .map(|t| t.resolve(|tmpl| text_resolver.resolve_template(tmpl)));
    if let Some((text, markup)) = &asset_text {
        let stale = c
            .text
            .as_ref()
            .is_none_or(|(t, col, m, _)| t != text || *col != look.font || *m != *markup);
        if stale {
            let font = format!("{} {}", f.font, (config_size.h / 4.).round());
            let tex = crate::render::text::render(
                text,
                &font,
                look.font,
                TextAlign::Center,
                *markup,
                scale,
            )
            .ok()
            .flatten()
            .and_then(|s| upload(renderer, s, scale).ok());
            c.text = Some((text.clone(), look.font, *markup, tex));
        }
    }
    let text_width = match (&asset_text, &c.text) {
        (Some(_), Some((_, _, _, Some(buf)))) => Some(buf.logical_size().w),
        _ => None,
    };

    let suppress_dots = auth.visible_text.is_some();
    let anim_len = if suppress_dots { 0 } else { auth.password_len };
    let has_input = anim_len > 0 || auth.visible_text.is_some_and(|t| !t.is_empty());
    c.anim.update(
        &Inputs {
            fade_on_empty: f.fade_on_empty,
            len: anim_len,
            has_input,
            suppress_dots,
            checking: auth.auth == AuthState::Validating,
            check_text_empty: f.check.text.is_empty(),
            width: config_size.w,
            height: config_size.h,
            text_width,
            outline: look.outline,
            inner: look.inner,
            borderless: ow == 0.,
        },
        clock,
        animations,
    );
    let alpha = c.anim.alpha();
    if alpha <= 0. {
        return (c.anim.animating(), c.anim.next_wake(), None);
    }

    let size = Size::<f64, Logical>::from((c.anim.width(), config_size.h));
    let outer = size + Size::from((2. * ow, 2. * ow));
    let loc = place(&f.common, outer, output);
    let status = (
        c.anim.animating(),
        c.anim.next_wake(),
        Some(Rectangle::new(loc, outer)),
    );

    let inner_loc = Point::<f64, Logical>::from((loc.x + ow, loc.y + ow));
    let outer_radius =
        shape::resolve_radius(f.corner_radius.map(|r| r.expanded_by(ow as f32)), outer);
    let inner_radius = outer_radius.expanded_by(-(ow as f32));
    // hyprlock skips the shadow while the width animates.
    let shadow = if c.anim.width_animating() {
        Shadow::default()
    } else {
        f.shadow
    };

    // Front-to-back order is reversed at the end of `draw`, so push back to front.
    let mut push = |e: shape::Element| elements.push(e.into());

    // Body: inner fill plus the outline (an outline border around a filled box).
    c.body.render(
        renderer,
        shape::Params {
            size: outer,
            fill: None,
            border: (ow > 0.).then_some(Border {
                width: ow,
                gradient: c.anim.outline(),
            }),
            radius: Some(outer_radius),
            shadow,
            scale,
            alpha,
        },
        loc,
        &mut push,
    );
    c.fill.render(
        renderer,
        shape::Params {
            size,
            fill: Some(c.anim.inner()),
            border: None,
            radius: Some(inner_radius),
            shadow: Shadow::default(),
            scale,
            alpha,
        },
        inner_loc,
        &mut push,
    );

    // Hide-input: a quarter of the outline in a random colour per keystroke. As in hyprlock,
    // the whole outline is drawn and clipped to the quadrant.
    if let Some((colour, quadrant)) = look.hidden {
        if ow > 0. {
            let q = Size::<f64, Logical>::from((outer.w / 2., outer.h / 2.));
            let qloc = Point::<f64, Logical>::from((
                loc.x + if quadrant % 2 == 1 { q.w } else { 0. },
                loc.y + if quadrant > 1 { q.h } else { 0. },
            ));
            let clip = Rectangle::new(qloc, q).to_physical_precise_round(scale);
            c.hidden.render(
                renderer,
                shape::Params {
                    size: outer,
                    fill: None,
                    border: Some(Border {
                        width: ow,
                        gradient: colour.into(),
                    }),
                    radius: Some(outer_radius),
                    shadow: Shadow::default(),
                    scale,
                    alpha,
                },
                loc,
                &mut |e| {
                    if let shape::Element::Border(b) = e {
                        if let Some(e) = CropRenderElement::from_element(b, scale, clip) {
                            elements.push(CanvasElement::CroppedBorder(e));
                        }
                    }
                },
            );
        }
    } else if f.hide_input.is_none() && c.anim.dots() > 0. {
        let amount = c.anim.dots();
        match &f.dots.text {
            Some(t) => {
                // Re-render when the colour (fail, check) or the size changes.
                let d = dot_size(f, size.h);
                let key = (look.font, d);
                if c.dot_text.as_ref().is_none_or(|(k, _)| *k != key) {
                    let font = format!("{} {}", f.font, d);
                    let buf = crate::render::text::render(
                        t,
                        &font,
                        look.font,
                        TextAlign::Center,
                        false,
                        scale,
                    )
                    .ok()
                    .flatten()
                    .and_then(|s| upload(renderer, s, scale).ok());
                    c.dot_text = Some((key, buf));
                }
                if let Some((_, Some(buf))) = &c.dot_text {
                    let (rects, _) = dot_rects(f, size, amount, Some(buf.logical_size()));
                    for (r, a) in &rects {
                        elements.push(CanvasElement::Texture(
                            TextureRenderElement::from_texture_buffer(
                                buf.clone(),
                                (inner_loc.x + r.loc.x, inner_loc.y + r.loc.y),
                                alpha * a,
                                None,
                                Some(r.size),
                                Kind::Unspecified,
                            ),
                        ));
                    }
                }
            }
            None => {
                let (rects, radius) = dot_rects(f, size, amount, None);
                c.dots.resize_with(rects.len(), RoundedBox::new);
                for (b, (r, a)) in c.dots.iter_mut().zip(&rects) {
                    b.render(
                        renderer,
                        shape::Params {
                            size: r.size,
                            fill: Some(look.font),
                            border: None,
                            radius: Some(CornerRadius::from(radius as f32)),
                            shadow: Shadow::default(),
                            scale,
                            alpha: alpha * a,
                        },
                        Point::from((inner_loc.x + r.loc.x, inner_loc.y + r.loc.y)),
                        &mut |e| elements.push(e.into()),
                    );
                }
            }
        }
    }

    // Placeholder / check / fail text, centred, at a quarter of the field height (hyprlock).
    if look.text.is_some() {
        if let Some((_, _, _, Some(buf))) = &c.text {
            let ts = buf.logical_size();
            // Clip to the field width, as hyprlock scissors it.
            let w = ts.w.min(size.w);
            let src = Rectangle::new(Point::from(((ts.w - w) / 2., 0.)), Size::from((w, ts.h)));
            elements.push(CanvasElement::Texture(
                TextureRenderElement::from_texture_buffer(
                    buf.clone(),
                    (
                        inner_loc.x + (size.w - w) / 2.,
                        inner_loc.y + (size.h - ts.h) / 2.,
                    ),
                    alpha,
                    Some(src),
                    Some(Size::from((w, ts.h))),
                    Kind::Unspecified,
                ),
            ));
        }
    }
    status
}

/// Upload a cairo surface as a texture at `scale`.
fn upload(
    renderer: &mut GlesRenderer,
    surface: pangocairo::cairo::ImageSurface,
    scale: f64,
) -> anyhow::Result<TextureBuffer<GlesTexture>> {
    let mem = cairo_to_memory(surface, scale)?;
    crate::render::upload_memory(renderer, &mem)
}

fn render_ring_look(
    renderer: &mut GlesRenderer,
    ring: &RingIndicator,
    frame: &RingFrame,
    look: &Look,
    scale: f64,
) -> anyhow::Result<RingTexture> {
    let scale = ring::render_scale(ring, scale);
    let (surface, centre) = ring::render_look(ring, frame, look, scale)?;
    let mem = cairo_to_memory(surface, scale)?;
    Ok((crate::render::upload_memory(renderer, &mem)?, centre))
}

fn render_ring(
    renderer: &mut GlesRenderer,
    ring: &RingIndicator,
    frame: &RingFrame,
    scale: f64,
) -> anyhow::Result<Option<RingTexture>> {
    let scale = ring::render_scale(ring, scale);
    let Some((surface, centre)) = ring::render(ring, frame, scale)? else {
        return Ok(None);
    };
    let mem = cairo_to_memory(surface, scale)?;
    Ok(Some((
        crate::render::upload_memory(renderer, &mem)?,
        centre,
    )))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::{Common, HAlign, InputField, Length, OutputMatch, Shape, VAlign, Widget};

    #[test]
    fn crossfade_is_linear_and_ends() {
        let at = |ms| crossfade_alpha(Duration::from_millis(ms), 2000);
        assert_eq!(at(0), Some(0.));
        assert_eq!(at(500), Some(0.25));
        assert_eq!(at(1000), Some(0.5));
        assert_eq!(at(1999).map(|p| p > 0.99), Some(true));
        assert_eq!(at(2000), None);
        assert_eq!(at(9000), None);
        // No duration: nothing to fade.
        assert_eq!(crossfade_alpha(Duration::ZERO, 0), None);
    }

    fn common(halign: HAlign, valign: VAlign, x: f64, y: f64) -> Common {
        Common {
            output: None,
            position: (Length::Px(x), Length::Px(y)),
            halign,
            valign,
            z_index: 0,
        }
    }

    #[test]
    fn buffer_size_rounds_like_wlroots() {
        let at = |w, h, scale| buffer_size(Size::from((w, h)), scale);
        assert_eq!(at(213, 160, 1.5), (320, 240).into());
        assert_eq!(at(209, 131, 1.5), (314, 197).into());
        assert_eq!(at(256, 192, 1.25), (320, 240).into());
        assert_eq!(at(160, 120, 2.), (320, 240).into());
    }

    #[test]
    fn ring_nudge_matches_swaylock() {
        assert_eq!(ring_nudge(1.), 2.);
        assert_eq!(ring_nudge(1.5), 1.);
        assert_eq!(ring_nudge(2.), 1.);
    }

    /// hyprlock's rotation correction: against an edge, the rotated bounding box touches it.
    /// 100x20 turned 90 degrees has a 20x100 bounding box, centred on the box.
    #[test]
    fn place_rotated_keeps_the_bounding_box_on_the_edge() {
        let out = Size::from((300., 200.));
        let s = Size::from((100., 20.));
        let quarter = std::f64::consts::FRAC_PI_2;
        let at = |c| place_rotated(&c, s, quarter, out);
        let near = |a: Point<f64, Logical>, b: (f64, f64)| {
            assert!(
                (a.x - b.0).abs() < 1e-9 && (a.y - b.1).abs() < 1e-9,
                "{a:?} != {b:?}"
            );
        };
        // rot = ((100 - 20) / 2, (20 - 100) / 2) = (40, -40): the bounding box's top-left is
        // (0, 0), so the unrotated top-left is (-40, 40).
        near(at(common(HAlign::Left, VAlign::Top, 0., 0.)), (-40., 40.));
        near(
            at(common(HAlign::Right, VAlign::Bottom, 0., 0.)),
            (300. - 100. + 40., 200. - 20. - 40.),
        );
        // Centre and none get no correction.
        for (h, v) in [
            (HAlign::Center, VAlign::Center),
            (HAlign::None, VAlign::None),
        ] {
            let c = common(h, v, 7., 9.);
            near(at(c.clone()), {
                let p = place(&c, s, out);
                (p.x, p.y)
            });
        }
        // Angle 0 is place() for every alignment.
        for h in [HAlign::Left, HAlign::Center, HAlign::Right, HAlign::None] {
            for v in [VAlign::Top, VAlign::Center, VAlign::Bottom, VAlign::None] {
                let c = common(h, v, 3., -4.);
                assert_eq!(place_rotated(&c, s, 0., out), place(&c, s, out));
            }
        }
    }

    /// hyprlock's `posFromHVAlign`, with y flipped: positive y moves up from the chosen edge.
    #[test]
    fn place_follows_hyprlock_alignment() {
        let out = Size::from((300., 200.));
        let s = Size::from((20., 10.));
        let at = |c| place(&c, s, out);
        assert_eq!(
            at(common(HAlign::Center, VAlign::Center, 0., 0.)),
            (140., 95.).into()
        );
        assert_eq!(
            at(common(HAlign::Left, VAlign::Top, 5., -5.)),
            (5., 5.).into()
        );
        assert_eq!(
            at(common(HAlign::Right, VAlign::Bottom, -5., 5.)),
            (275., 185.).into()
        );
        // "none": the position alone, from the bottom-left corner, y up.
        assert_eq!(
            at(common(HAlign::None, VAlign::None, 10., 100.)),
            (10., 90.).into()
        );
    }

    #[test]
    fn layout_populates_logical_bounding_rects_and_filters_by_output() {
        let mut canvas = WidgetCanvas::new();
        canvas.size = Size::from((1280, 800));
        // Fractional scale must not distort logical hit-test coordinates.
        canvas.scale = 1.5;

        let mut field = InputField {
            size: (Length::Px(300.), Length::Px(50.)),
            fade_on_empty: None,
            common: common(HAlign::Center, VAlign::Center, 0., -20.),
            ..InputField::default()
        };
        field.outline.width = 4.;

        let shape = Shape {
            size: (Length::Px(100.), Length::Px(40.)),
            common: common(HAlign::Left, VAlign::Top, 10., -15.),
            ..Shape::default()
        };

        let mut other_output_shape = Shape {
            size: (Length::Px(50.), Length::Px(50.)),
            ..Shape::default()
        };
        other_output_shape.common.output = Some(OutputMatch::Name("HDMI-A-1".into()));

        let widgets = vec![
            Widget::Background(Background::default()),
            Widget::InputField(field),
            Widget::Shape(shape),
            Widget::Shape(other_output_shape),
        ];
        let info = OutputInfo {
            name: Some("eDP-1".into()),
            description: None,
        };
        canvas.layout(&widgets, &info);

        // Background covers the full logical surface.
        assert_eq!(
            canvas.widget_rect(0),
            Some(Rectangle::new((0., 0.).into(), (1280., 800.).into()))
        );

        // InputField outer box is (300 + 8) x (50 + 8) = 308 x 58, centred, y shifted down by 20.
        let expected_field = Rectangle::new(
            ((1280. - 308.) / 2., (800. - 58.) / 2. + 20.).into(),
            (308., 58.).into(),
        );
        assert_eq!(canvas.widget_rect(1), Some(expected_field));
        assert_eq!(canvas.input_field_rect(), Some(expected_field));

        // Shape at (10, 15) with size 100x40.
        assert_eq!(
            canvas.widget_rect(2),
            Some(Rectangle::new((10., 15.).into(), (100., 40.).into()))
        );

        // Widget 3 targets a different output and is excluded.
        assert_eq!(canvas.widget_rect(3), None);
        assert_eq!(canvas.widget_rects().len(), 3);
    }

    #[test]
    fn rotated_rect_computes_axis_aligned_logical_bounds() {
        let out = Size::from((300., 200.));
        let s = Size::from((100., 20.));
        let quarter = std::f64::consts::FRAC_PI_2;
        let loc = place_rotated(&common(HAlign::Left, VAlign::Top, 0., 0.), s, quarter, out);
        let rect = rotated_rect(loc, s, quarter);
        assert!(rect.loc.x.abs() < 1e-9, "{rect:?}");
        assert!(rect.loc.y.abs() < 1e-9, "{rect:?}");
        assert!((rect.size.w - 20.).abs() < 1e-9, "{rect:?}");
        assert!((rect.size.h - 100.).abs() < 1e-9, "{rect:?}");
    }

    #[test]
    fn layout_picks_last_matching_background_and_sorts_by_z_index() {
        let mut canvas = WidgetCanvas::new();
        canvas.size = Size::from((1920, 1080));
        canvas.scale = 1.25;

        let mut bg1 = Background::default();
        bg1.common.z_index = -10;
        let mut bg2 = Background::default();
        bg2.common.z_index = -5;

        let mut front = Shape {
            size: (Length::Fraction(0.25), Length::Px(40.)),
            common: common(HAlign::Right, VAlign::Bottom, -10., 10.),
            ..Shape::default()
        };
        front.common.z_index = 10;

        let mut ring = RingIndicator {
            radius: 50.,
            thickness: 8.,
            common: common(HAlign::Center, VAlign::Center, 0., 0.),
            ..RingIndicator::default()
        };
        ring.common.z_index = 2;

        let widgets = vec![
            Widget::Background(bg1),
            Widget::Shape(front),
            Widget::Background(bg2),
            Widget::RingIndicator(ring),
        ];
        canvas.layout(&widgets, &OutputInfo::default());

        // Only the last matching background (index 2) is kept; order is ascending z-index:
        // bg2 (-5), ring (2), front (10).
        let indices: Vec<usize> = canvas.widget_rects().iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, vec![2, 3, 1]);
        assert_eq!(canvas.widget_rect(0), None);
        assert_eq!(canvas.input_field_rect(), None);

        // Ring diameter is 2 * (50 + 8) = 116; ring_nudge(1.25) = 2 / ceil(1.25) = 1.
        let ring_rect = canvas.widget_rect(3).unwrap();
        assert_eq!(
            ring_rect,
            Rectangle::new(
                ((1920. - 116.) / 2. + 1., (1080. - 116.) / 2.).into(),
                (116., 116.).into()
            )
        );

        // Percentage-width shape: 25% of 1920 = 480.
        let shape_rect = canvas.widget_rect(1).unwrap();
        assert_eq!(
            shape_rect,
            Rectangle::new(
                (1920. - 480. - 10., 1080. - 40. - 10.).into(),
                (480., 40.).into()
            )
        );
    }

    #[test]
    fn hidden_fade_on_empty_input_field_has_no_rect_on_layout_or_relayout() {
        let mut canvas = WidgetCanvas::new();
        canvas.size = Size::from((1280, 800));
        canvas.scale = 1.5;

        let field = InputField {
            size: (Length::Px(300.), Length::Px(50.)),
            fade_on_empty: Some(2000),
            ..InputField::default()
        };
        let widgets = vec![Widget::InputField(field)];

        // Fresh FieldAnim starts at alpha 0 with fade_on_empty: must not expose a hit-test rect.
        canvas.layout(&widgets, &OutputInfo::default());
        assert_eq!(canvas.input_field_rect(), None);
        assert_eq!(canvas.widget_rect(0), None);

        // Relayout (e.g. scale change) preserving the hidden FieldAnim also keeps rect as None.
        canvas.scale = 2.0;
        canvas.layout(&widgets, &OutputInfo::default());
        assert_eq!(canvas.input_field_rect(), None);
        assert_eq!(canvas.widget_rect(0), None);
    }
}
