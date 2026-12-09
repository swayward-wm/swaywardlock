//! Shared KDL configuration vocabulary, widget nodes, animations, and `include` machinery.
//!
//! The shared vocabulary (colours, gradients, blur, `include`) decodes with code copied from
//! swayward-config (`copied/`, `include.rs`), so it matches swayward byte for byte.

#[macro_use]
pub mod copied;
pub mod include;
pub mod widgets;

pub use copied::animations::{
    Animation, Curve as AnimationCurve, EasingParams, Kind as AnimationKind,
};
pub use copied::color::{
    Color, CornerRadius, Gradient, GradientColorSpace, GradientInterpolation, HueInterpolation,
};
pub use copied::effects::Blur;
pub use copied::error::{ConfigIncludeError, ConfigParseResult};
pub use copied::merge_with::MergeWith;
pub use copied::shadow::Shadow;
pub use include::{decode_include, parse_with_includes, BasePath};
use knuffel::errors::DecodeError;
pub use widgets::*;

/// Longest animation a config may ask for. The fade-out runs before every unlock, so a value
/// like `duration-ms 4294967295` (or a very soft spring) would hold the session locked; the
/// input field's animations keep the redraw ticker running for as long as they last.
pub const MAX_ANIMATION: std::time::Duration = std::time::Duration::from_secs(3);

/// The control-point y values a `cubic-bezier` may use: up to 2 units of overshoot either way.
/// The runtime clamps eased progress to this range too.
const BEZIER_Y: std::ops::RangeInclusive<f64> = -2.0..=3.0;

/// Animations for the screen. Each uses swayward's animation syntax (`duration-ms` + `curve`,
/// or `spring ...`, or `off`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Animations {
    /// `animations { off }` disables every animation.
    pub off: bool,
    pub fade_in: Animation,
    pub fade_out: Animation,
    pub input_field_fade: Animation,
    pub input_field_width: Animation,
    pub input_field_colors: Animation,
    pub input_field_dots: Animation,
    /// The swayward ring style: state colour crossfade.
    pub ring_colors: Animation,
    /// The swayward ring style: typing highlight sweep and its trail.
    pub ring_highlight: Animation,
    /// The swayward ring style: fade and scale in, fade out.
    pub ring_appear: Animation,
    /// The swayward ring style: shake and flash on a wrong password.
    pub ring_wrong: Animation,
}

fn easing(ms: u32, curve: AnimationCurve) -> Animation {
    Animation {
        off: false,
        kind: AnimationKind::Easing(EasingParams {
            duration_ms: ms,
            curve,
        }),
    }
}

impl Default for Animations {
    /// Close to hyprlock's defaults: short fades.
    fn default() -> Self {
        Self {
            off: false,
            fade_in: easing(200, AnimationCurve::EaseOutCubic),
            fade_out: easing(200, AnimationCurve::EaseOutCubic),
            input_field_fade: easing(300, AnimationCurve::EaseOutCubic),
            input_field_width: easing(300, AnimationCurve::EaseOutCubic),
            input_field_colors: easing(300, AnimationCurve::Linear),
            input_field_dots: easing(200, AnimationCurve::Linear),
            ring_colors: easing(250, AnimationCurve::EaseOutCubic),
            ring_highlight: easing(180, AnimationCurve::EaseOutCubic),
            ring_appear: easing(250, AnimationCurve::EaseOutCubic),
            ring_wrong: easing(450, AnimationCurve::Linear),
        }
    }
}

impl Animations {
    /// The effective animation, honouring the global `off`.
    pub fn get(&self, a: Animation) -> Animation {
        if self.off {
            Animation { off: true, ..a }
        } else {
            a
        }
    }
}

/// How long `anim` takes over a 0..1 range, as the fade and field runtimes build it.
fn animation_length(anim: Animation) -> std::time::Duration {
    let clock = crate::animation::Clock::default();
    crate::animation::Animation::new(clock, 1., 0., 0., anim).duration()
}

/// Decode an `animations { ... }` block into `anims`, validating bezier overshoot and duration.
pub fn decode_animations<S: knuffel::traits::ErrorSpan>(
    node: &knuffel::ast::SpannedNode<S>,
    ctx: &mut knuffel::decode::Context<S>,
    anims: &mut Animations,
) -> Result<(), DecodeError<S>> {
    copied::utils::expect_only_children(node, ctx);
    for child in node.children() {
        let slot = match &**child.node_name {
            "off" => {
                knuffel::decode::check_flag_node(child, ctx);
                anims.off = true;
                continue;
            }
            "fade-in" => &mut anims.fade_in,
            "fade-out" => &mut anims.fade_out,
            "input-field-fade" => &mut anims.input_field_fade,
            "input-field-width" => &mut anims.input_field_width,
            "input-field-colors" => &mut anims.input_field_colors,
            "input-field-dots" => &mut anims.input_field_dots,
            "ring-colors" => &mut anims.ring_colors,
            "ring-highlight" => &mut anims.ring_highlight,
            "ring-appear" => &mut anims.ring_appear,
            "ring-wrong" => &mut anims.ring_wrong,
            other => {
                ctx.emit_error(DecodeError::unexpected(
                    child,
                    "node",
                    format!(
                        "unexpected animation `{}`; expected fade-in, fade-out, input-field-fade, input-field-width, input-field-colors, input-field-dots, ring-colors, ring-highlight, ring-appear or ring-wrong",
                        other.escape_default()
                    ),
                ));
                continue;
            }
        };
        *slot = Animation::decode_node(child, ctx, *slot, |_, _| Ok(false))?;
        let name = &**child.node_name;
        if let AnimationKind::Easing(EasingParams {
            curve: AnimationCurve::CubicBezier(_, y1, _, y2),
            ..
        }) = slot.kind
        {
            if !(BEZIER_Y.contains(&y1) && BEZIER_Y.contains(&y2)) {
                ctx.emit_error(DecodeError::conversion(
                    &child.node_name,
                    format!(
                        "{name}: cubic-bezier y values must be between {} and {}; a larger \
                         overshoot is not an animation",
                        BEZIER_Y.start(),
                        BEZIER_Y.end()
                    ),
                ));
            }
        }
        let length = animation_length(*slot);
        if length > MAX_ANIMATION {
            let why = if matches!(name, "fade-in" | "fade-out") {
                "or a typo keeps the screen dark and the session locked for that long"
            } else {
                "or a typo redraws every output at 60 Hz for that long"
            };
            ctx.emit_error(DecodeError::conversion(
                &child.node_name,
                format!(
                    "{name} takes {} ms; at most {} ms is allowed, {why}",
                    length.as_millis(),
                    MAX_ANIMATION.as_millis()
                ),
            ));
        }
    }
    Ok(())
}
