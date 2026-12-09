//! The `input-field` widget: hyprlock's password field.
//!
//! [`Look::new`] is a pure function from config + lock state to what to draw, following hyprlock's
//! `CPasswordInputField::updateColors` / `updatePlaceholder` / `draw`. The rendering below turns a
//! `Look` into elements with the shape renderer (box, outline) and textures (dots text,
//! placeholder).

use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::config::{Color, DotRadius, Gradient, InputField};
use crate::state::{AuthState, AuthView};

/// Text displayed in the input field: either a KDL template (`$VAR`-expanded and rendered with
/// Pango markup) or literal user input (displayed verbatim without `$VAR` expansion or markup).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookText {
    Template(String),
    Literal(String),
}

impl LookText {
    pub fn as_str(&self) -> &str {
        match self {
            LookText::Template(s) | LookText::Literal(s) => s,
        }
    }

    pub fn is_literal(&self) -> bool {
        matches!(self, LookText::Literal(_))
    }

    /// Resolve to display text and whether Pango markup should be enabled.
    /// Templates pass through `expand` and render with `markup = true`; literals bypass `expand`
    /// and render with `markup = false`.
    pub fn resolve(&self, expand: impl FnOnce(&str) -> String) -> (String, bool) {
        match self {
            LookText::Template(s) => (expand(s), true),
            LookText::Literal(s) => (s.clone(), false),
        }
    }
}

/// What the field looks like this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub outline: Gradient,
    pub inner: Color,
    pub font: Color,
    /// Number of dots (typed characters) this state asks for: 0 while checking unless a check text
    /// is set. Display only: the password is gone from the buffer while it is checked, so
    /// `FieldAnim` holds the dots then (hyprlock's `updateDots`).
    pub dots: usize,
    /// The placeholder / check / fail template or literal visible text to show, or `None` when
    /// dots show instead.
    pub text: Option<LookText>,
    /// The text hyprlock keeps as the field's text asset, whose width the field grows to fit
    /// while empty (or while showing literal `visible_text`): `text`, or the placeholder while
    /// checking with no check text (kept but not drawn). `None` once there are masked characters.
    pub asset: Option<LookText>,
    /// Hide-input: the random recolour for this keystroke, as (colour, quadrant 0..4).
    pub hidden: Option<(Color, u8)>,
    /// Overall opacity (fade-on-empty).
    pub visible: bool,
}

impl Look {
    pub fn new(f: &InputField, s: &AuthView<'_>, fail_shown: bool) -> Self {
        let checking = s.auth == AuthState::Validating;
        let visible_text = s.visible_text;
        let len = if visible_text.is_some() {
            0
        } else {
            s.password_len
        };
        let has_input = visible_text.is_some_and(|t| !t.is_empty()) || len > 0;
        let numlock = s.num_lock != f.invert_numlock;
        let borderless = f.outline.width == 0.;

        // hyprlock: caps+num (if set) > caps > num (if set); then checking / fail override.
        let mut target: Option<Gradient> = None;
        if s.caps_lock && numlock && f.bothlock_color.is_some() {
            target = f.bothlock_color;
        } else if s.caps_lock {
            target = Some(f.capslock_color.unwrap_or(f.fail.color));
        } else if numlock && f.numlock_color.is_some() {
            target = f.numlock_color;
        }
        if checking {
            target = Some(f.check.color);
        } else if fail_shown && !has_input {
            target = Some(f.fail.color);
        }

        let mut outline = f.outline.gradient;
        let mut inner = f.inner_color;
        let mut font = f.font_color;
        if fail_shown {
            font = f.fail.color.from;
        } else if checking && !f.check.text.is_empty() {
            font = f.check.color.from;
        }
        if let Some(t) = target {
            match (borderless, f.swap_font_color) {
                (true, true) => font = t.from,
                (true, false) => {
                    inner = t.from;
                    // When the inner colour changes, the font cannot be the fail colour.
                    font = f.font_color;
                }
                (false, _) => outline = t,
            }
        }

        if !s.focused {
            const UNFOCUSED_ALPHA: f32 = 0.55;
            outline.from *= UNFOCUSED_ALPHA;
            outline.to *= UNFOCUSED_ALPHA;
            inner *= UNFOCUSED_ALPHA;
            font *= UNFOCUSED_ALPHA;
        }

        let idle_text = match s.prompt_override {
            Some(prompt) => prompt.to_owned(),
            None => f.placeholder.clone(),
        };
        let asset = if let Some(text) = visible_text.filter(|t| !t.is_empty()) {
            if checking {
                if f.check.text.is_empty() {
                    Some(LookText::Template(f.placeholder.clone()))
                } else {
                    Some(LookText::Template(f.check.text.clone()))
                }
            } else {
                Some(LookText::Literal(text.to_owned()))
            }
        } else if len > 0 {
            None
        } else if fail_shown {
            Some(LookText::Template(f.fail.text.clone()))
        } else if checking && !f.check.text.is_empty() {
            Some(LookText::Template(f.check.text.clone()))
        } else if checking {
            Some(LookText::Template(f.placeholder.clone()))
        } else {
            Some(LookText::Template(idle_text))
        };
        let text = if checking && f.check.text.is_empty() && !fail_shown {
            None
        } else {
            asset.clone()
        };

        let dots = if visible_text.is_some() || (checking && f.check.text.is_empty()) {
            0
        } else {
            len
        };

        let hidden = f
            .hide_input
            .filter(|_| visible_text.is_none() && len > 0 && !checking)
            .map(|base| hidden_colour(base, s.keystrokes));

        Self {
            outline,
            inner,
            font,
            dots,
            text,
            asset,
            hidden,
            visible: true,
        }
    }
}

/// hyprlock's hide-input: rotate the base colour's OkLab hue to a pseudo-random angle and pick a
/// different quadrant on each keystroke. Seeded by the keystroke count, so it changes per key
/// but never reflects the password itself.
fn hidden_colour(base: Color, keystrokes: u64) -> (Color, u8) {
    let mut rng = fastrand::Rng::with_seed(keystrokes.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let (l, a, b) = srgb_to_oklab(base);
    let chroma = (a * a + b * b).sqrt();
    let hue = rng.f32() * std::f32::consts::TAU;
    let c = oklab_to_srgb(l, chroma * hue.cos(), chroma * hue.sin(), base.a);
    (c, (keystrokes % 4) as u8)
}

pub(crate) fn srgb_to_oklab(c: Color) -> (f32, f32, f32) {
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (lin(c.r), lin(c.g), lin(c.b));
    let l = (0.412_221_5 * r + 0.536_332_55 * g + 0.051_445_99 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    (
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    )
}

pub(crate) fn oklab_to_srgb(l: f32, a: f32, b: f32, alpha: f32) -> Color {
    let l_ = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m_ = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s_ = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    let r = 4.076_741_7 * l_ - 3.307_711_6 * m_ + 0.230_969_94 * s_;
    let g = -1.268_438 * l_ + 2.609_757_4 * m_ - 0.341_319_38 * s_;
    let bb = -0.004_196_086_3 * l_ - 0.703_418_6 * m_ + 1.707_614_7 * s_;
    let enc = |v: f32| {
        let v = v.clamp(0., 1.);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    };
    Color::from_array_unpremul([enc(r), enc(g), enc(bb), alpha])
}

/// The side of a square dot in a field of height `h` (hyprlock's `RECTPASSSIZE`); also the font
/// size for text dots.
pub fn dot_size(f: &InputField, h: f64) -> f64 {
    ((h * f.dots.size * 0.5).round() * 2.).max(1.)
}

/// A dot's rectangle (relative to the field) and its alpha factor.
pub type Dot = (Rectangle<f64, Logical>, f32);

/// Dot geometry within a field of `size`, following hyprlock's `draw`: returns the visible dots
/// (logical rectangle relative to the field's top-left, and an alpha factor 0..1) and the dot
/// corner radius. `amount` is the animated, fractional dot count: the dot being added fades in,
/// and once more dots than fit are typed the last `max` are shown centred while the oldest one
/// fades out. Text dots pass their texture's size as `text`; square dots pass `None`.
pub fn dot_rects(
    f: &InputField,
    size: Size<f64, Logical>,
    amount: f64,
    text: Option<Size<f64, Logical>>,
) -> (Vec<Dot>, f64) {
    let square = dot_size(f, size.h);
    let dot = text.unwrap_or(Size::from((square, square)));
    let d = dot.w.max(1.);
    let spacing = (d * f.dots.spacing).floor();
    let pad = (size.h - dot.h) / 2.;
    let area = size.w - 2. * pad;
    let step = d + spacing;
    let max_dots = ((area / step).round() as i64).max(1);
    // The animated count can overshoot; only the last `max_dots` + 1 are ever drawn, but the
    // window position needs a sane, finite count (a password holds at most 1024 bytes).
    let amount = if amount.is_finite() {
        amount.clamp(0., 4096.)
    } else {
        0.
    };
    let floored = amount.floor();
    let frac = amount - floored;
    let width = step * amount - spacing;
    let mut x0 = if f.dots.center {
        (area - width) / 2. + pad
    } else {
        pad
    };
    if amount > max_dots as f64 {
        x0 = (size.w + max_dots as f64 * step - spacing - 2. * width) / 2.;
    }
    let mut rects = Vec::new();
    // hyprlock walks every dot and skips all but the window; walk only the window.
    for i in (floored as i64 - max_dots).max(0)..amount.ceil() as i64 {
        let mut alpha = 1.;
        if frac != 0. {
            if i == floored as i64 {
                alpha = frac as f32;
            } else if i == floored as i64 - max_dots {
                alpha = (1. - frac) as f32;
            }
        }
        let loc = Point::from((x0 + i as f64 * step, pad));
        rects.push((Rectangle::new(loc, dot), alpha));
    }
    let round = d / 2.;
    let radius = match f.dots.corner_radius {
        DotRadius::Round => round,
        DotRadius::Inherit => f
            .corner_radius
            .map_or(round, |r| f64::from(r.top_left) * f.dots.size),
        DotRadius::Px(r) => r,
    };
    (rects, radius.min(dot.w.min(dot.h) / 2.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::InputState;

    #[test]
    fn idle_shows_placeholder_and_default_colours() {
        let f = InputField::default();
        let s = AuthView::default();
        let look = Look::new(&f, &s, false);
        assert_eq!(
            look.text,
            Some(LookText::Template("<i>Input Password</i>".into()))
        );
        assert_eq!(look.outline, f.outline.gradient);
        assert_eq!(look.dots, 0);
    }

    #[test]
    fn typing_shows_dots_and_capslock_colours_the_outline() {
        let f = InputField::default();
        let mut s = AuthView {
            input: InputState::Letter,
            password_len: 3,
            keystrokes: 3,
            ..AuthView::default()
        };
        let look = Look::new(&f, &s, false);
        assert_eq!((look.dots, look.text.clone()), (3, None));
        s.caps_lock = true;
        // No capslock colour set: hyprlock falls back to the fail colour.
        assert_eq!(Look::new(&f, &s, false).outline, f.fail.color);
    }

    #[test]
    fn checking_and_failed_states() {
        let mut f = InputField::default();
        let mut s = AuthView {
            auth: AuthState::Validating,
            ..AuthView::default()
        };
        let look = Look::new(&f, &s, false);
        assert_eq!(look.outline, f.check.color);
        assert_eq!((look.dots, look.text.clone()), (0, None));
        f.check.text = "Checking…".into();
        assert_eq!(
            Look::new(&f, &s, false).text,
            Some(LookText::Template("Checking…".into()))
        );

        s.auth = AuthState::Invalid;
        let look = Look::new(&f, &s, true);
        assert_eq!(look.outline, f.fail.color);
        assert_eq!(look.font, f.fail.color.from);
        assert_eq!(look.text, Some(LookText::Template("<i>$FAIL</i>".into())));
    }

    #[test]
    fn prompt_override_replaces_the_placeholder() {
        let f = InputField::default();
        let mut s = AuthView {
            prompt_override: Some("$PAMPROMPT"),
            ..AuthView::default()
        };
        assert_eq!(
            Look::new(&f, &s, false).text,
            Some(LookText::Template("$PAMPROMPT".into()))
        );
        s.prompt_override = None;
        assert_eq!(
            Look::new(&f, &s, false).text,
            Some(LookText::Template(f.placeholder.clone()))
        );
    }

    #[test]
    fn unfocused_dims_outline_inner_and_font() {
        let f = InputField::default();
        let focused = Look::new(&f, &AuthView::default(), false);
        let unfocused = Look::new(
            &f,
            &AuthView {
                focused: false,
                ..AuthView::default()
            },
            false,
        );
        assert!(unfocused.outline.from.a < focused.outline.from.a);
        assert!(unfocused.outline.to.a < focused.outline.to.a);
        assert!(unfocused.inner.a < focused.inner.a);
        assert!(unfocused.font.a < focused.font.a);
        assert_eq!(unfocused.outline.from.r, focused.outline.from.r);
        assert_eq!(unfocused.inner.r, focused.inner.r);
        assert_eq!(unfocused.font.r, focused.font.r);
    }

    #[test]
    fn visible_text_shows_literal_plaintext_without_dots_expansion_or_markup() {
        let f = InputField {
            hide_input: Some(Color::from_rgba8_unpremul(0, 255, 153, 238)),
            ..InputField::default()
        };
        let raw = "$USER $TIME <b>&amp;</b>";
        let s = AuthView {
            password_len: raw.len(),
            keystrokes: raw.len() as u64,
            visible_text: Some(raw),
            ..AuthView::default()
        };
        let look = Look::new(&f, &s, false);
        assert_eq!(look.text, Some(LookText::Literal(raw.into())));
        assert_eq!(look.asset, Some(LookText::Literal(raw.into())));
        assert!(look.text.as_ref().unwrap().is_literal());
        assert_eq!(look.dots, 0);
        assert_eq!(look.hidden, None);

        // Resolving literal text skips variable expansion and disables Pango markup.
        let vars = crate::textvars::Vars {
            user: "ada",
            time: (12, 34),
            ..crate::textvars::Vars::default()
        };
        let (resolved, markup) = look
            .asset
            .as_ref()
            .unwrap()
            .resolve(|tmpl| crate::textvars::substitute(tmpl, &vars));
        assert_eq!(resolved, raw);
        assert!(!markup);

        // Empty visible_text still suppresses dots/hidden and shows the prompt/placeholder as a
        // template (with variable expansion and markup enabled).
        let empty = AuthView {
            prompt_override: Some("<b>$USER</b>"),
            visible_text: Some(""),
            password_len: 3,
            ..AuthView::default()
        };
        let look = Look::new(&f, &empty, false);
        assert_eq!(look.text, Some(LookText::Template("<b>$USER</b>".into())));
        assert!(!look.text.as_ref().unwrap().is_literal());
        let (resolved, markup) = look
            .asset
            .as_ref()
            .unwrap()
            .resolve(|tmpl| crate::textvars::substitute(tmpl, &vars));
        assert_eq!(resolved, "<b>ada</b>");
        assert!(markup);
        assert_eq!(look.dots, 0);
        assert_eq!(look.hidden, None);
    }

    #[test]
    fn borderless_recolours_the_inner_box() {
        let mut f = InputField::default();
        f.outline.width = 0.;
        let s = AuthView {
            caps_lock: true,
            ..AuthView::default()
        };
        let look = Look::new(&f, &s, false);
        assert_eq!(look.inner, f.fail.color.from);
        assert_eq!(look.font, f.font_color);
        f.swap_font_color = true;
        let look = Look::new(&f, &s, false);
        assert_eq!((look.inner, look.font), (f.inner_color, f.fail.color.from));
    }

    #[test]
    fn hide_input_changes_per_keystroke_but_is_not_the_password() {
        let f = InputField {
            hide_input: Some(Color::from_rgba8_unpremul(0, 255, 153, 238)),
            ..InputField::default()
        };
        let mut a = AuthView {
            password_len: 1,
            keystrokes: 1,
            ..AuthView::default()
        };
        let b = AuthView {
            password_len: 1,
            keystrokes: 1,
            ..AuthView::default()
        };
        // Same keystroke count: identical look.
        assert_eq!(
            Look::new(&f, &a, false).hidden,
            Look::new(&f, &b, false).hidden
        );
        a.password_len = 2;
        a.keystrokes = 2;
        assert_ne!(
            Look::new(&f, &a, false).hidden,
            Look::new(&f, &b, false).hidden
        );
    }

    /// Text dots use the glyph's own size, and spacing follows its width (hyprlock).
    #[test]
    fn text_dots_use_their_natural_size() {
        let f = InputField::default();
        let size = Size::from((400., 90.));
        let (rects, _) = dot_rects(&f, size, 2., Some(Size::from((30., 20.))));
        let rects: Vec<_> = rects.into_iter().map(|(r, _)| r).collect();
        assert_eq!(rects[0].size, Size::from((30., 20.)));
        // spacing floor(30 * 0.2) = 6; vertically centred.
        assert_eq!(rects[1].loc.x - rects[0].loc.x, 36.);
        assert_eq!(rects[0].loc.y, 35.);
    }

    #[test]
    fn dot_radius_sentinels() {
        let mut f = InputField::default();
        let size = Size::from((400., 90.));
        f.dots.corner_radius = DotRadius::Px(4.);
        assert_eq!(dot_rects(&f, size, 1., None).1, 4.);
        // Inherit: the field's radius times the dot size, or round when the field is round.
        f.dots.corner_radius = DotRadius::Inherit;
        assert_eq!(dot_rects(&f, size, 1., None).1, 11.);
        f.corner_radius = Some(crate::config::CornerRadius::from(20.));
        assert_eq!(dot_rects(&f, size, 1., None).1, 5.);
    }

    #[test]
    fn dots_centre_and_cap_at_the_field_width() {
        let f = InputField::default();
        let size = Size::from((400., 90.));
        let (rects, r) = dot_rects(&f, size, 3., None);
        let rects: Vec<_> = rects.into_iter().map(|(r, _)| r).collect();
        // hyprlock: dot = round(90 * 0.25 * 0.5) * 2 = 22, spacing floor(22 * 0.2) = 4.
        assert_eq!(rects[0].size, Size::from((22., 22.)));
        assert_eq!(rects[1].loc.x - rects[0].loc.x, 26.);
        assert_eq!(r, 11.);
        let mid = (rects[0].loc.x + rects[2].loc.x + 22.) / 2.;
        assert!((mid - 200.).abs() < 0.5, "centred: {mid}");
        // hyprlock caps at round(area / (dot + spacing)) = round(332 / 26) = 13 dots, which can
        // run a little into the padding but never past the field.
        let (many, _) = dot_rects(&f, size, 500., None);
        assert_eq!(many.len(), 13);
        assert!(many.last().unwrap().0.loc.x + 22. <= 400.);
    }

    #[test]
    fn a_fractional_amount_fades_the_newest_dot_in() {
        let f = InputField::default();
        let size = Size::from((400., 90.));
        let (rects, _) = dot_rects(&f, size, 1.5, None);
        assert_eq!(rects.len(), 2);
        assert_eq!((rects[0].1, rects[1].1), (1., 0.5));
        // Centred on the fractional width: 1.5 * 26 - 4 = 35.
        let left = rects[0].0.loc.x;
        assert!((left - (400. - 35.) / 2.).abs() < 0.5, "{left}");
    }

    /// hyprlock's overflow window: with 13 dots fitting (400 x 90), 13.5 dots draw 14 rects with
    /// the oldest and the newest at half alpha, and whole counts draw exactly 13.
    #[test]
    fn overflow_shows_the_last_dots_with_partial_ends() {
        let f = InputField::default();
        let size = Size::from((400., 90.));
        let (rects, _) = dot_rects(&f, size, 13.5, None);
        assert_eq!(rects.len(), 14);
        assert_eq!((rects[0].1, rects[13].1), (0.5, 0.5));
        assert!(rects[1..13].iter().all(|r| r.1 == 1.));
        // Window position: the first rect is dot 0, which sits left of the field's centre
        // block; the block as a whole is centred on the field.
        let (whole, _) = dot_rects(&f, size, 14., None);
        assert_eq!(whole.len(), 13);
        let span = whole.last().unwrap().0.loc.x + 22. - whole[0].0.loc.x;
        let mid = whole[0].0.loc.x + span / 2.;
        assert!((mid - 200.).abs() < 0.5, "centred: {mid}");
    }

    /// The loop ran once per (fractional) dot: an animated count of 1e15 never finished.
    #[test]
    fn a_huge_or_non_finite_amount_draws_at_most_the_window() {
        let f = InputField::default();
        let size = Size::from((400., 90.));
        for amount in [1e15, f64::INFINITY, f64::NAN, -5.] {
            let (rects, _) = dot_rects(&f, size, amount, None);
            assert!(rects.len() <= 14, "{amount}: {}", rects.len());
        }
    }

    /// An overflowing count is centred even with `center=false`.
    #[test]
    fn overflow_centres_even_when_dots_are_left_aligned() {
        let mut f = InputField::default();
        f.dots.center = false;
        let size = Size::from((400., 90.));
        let (few, _) = dot_rects(&f, size, 3., None);
        assert_eq!(few[0].0.loc.x, 34.); // padding (90 - 22) / 2
        let (many, _) = dot_rects(&f, size, 20., None);
        let span = many.last().unwrap().0.loc.x + 22. - many[0].0.loc.x;
        let mid = many[0].0.loc.x + span / 2.;
        assert!((mid - 200.).abs() < 0.5, "centred: {mid}");
    }

    #[test]
    fn oklab_round_trips() {
        let c = Color::from_rgba8_unpremul(0x20, 0x80, 0xc0, 0xff);
        let (l, a, b) = srgb_to_oklab(c);
        let back = oklab_to_srgb(l, a, b, 1.);
        assert!(
            (back.r - c.r).abs() < 1e-3
                && (back.g - c.g).abs() < 1e-3
                && (back.b - c.b).abs() < 1e-3
        );
    }
}
