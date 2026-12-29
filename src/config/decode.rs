//! Root KDL decoder for `swaywardlock`, using `swayward_ui::config::include` for `include`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use knuffel::errors::DecodeError;
use swayward_ui::config::copied::error::{ConfigIncludeError, ConfigParseResult};
use swayward_ui::config::copied::utils::{expect_only_children, parse_arg_node};
use swayward_ui::config::include::{decode_include, parse_with_includes};
use swayward_ui::config::widgets::flag;

use super::{Config, Widget};

/// Internal root decoder; merges a KDL file into [`Config`] held in the context.
pub struct ConfigPart;

impl<S> knuffel::DecodeChildren<S> for ConfigPart
where
    S: knuffel::traits::ErrorSpan,
{
    fn decode_children(
        nodes: &[knuffel::ast::SpannedNode<S>],
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        let config = ctx.get::<Rc<RefCell<Config>>>().unwrap().clone();
        let mut seen = HashSet::new();

        for node in nodes {
            let name = &**node.node_name;

            // Widgets and includes repeat; settings sections appear once per file.
            if matches!(name, "general" | "auth" | "animations") && !seen.insert(name) {
                ctx.emit_error(DecodeError::unexpected(
                    &node.node_name,
                    "node",
                    format!("duplicate node `{name}`, single node expected"),
                ));
                continue;
            }

            match name {
                "general" => decode_general(node, ctx, &config)?,
                "auth" => decode_auth(node, ctx, &config)?,
                "animations" => {
                    let mut cfg = config.borrow_mut();
                    swayward_ui::config::decode_animations(node, ctx, &mut cfg.animations)?;
                }
                "background" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::Background(w));
                }
                "ring-indicator" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::RingIndicator(w));
                }
                "shape" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::Shape(w));
                }
                "label" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::Label(w));
                }
                "image" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::Image(w));
                }
                "input-field" => {
                    let w = knuffel::Decode::decode_node(node, ctx)?;
                    config.borrow_mut().widgets.push(Widget::InputField(w));
                }
                "include" => decode_include::<ConfigPart, Config, S>(node, ctx)?,
                name => ctx.emit_error(DecodeError::unexpected(
                    node,
                    "node",
                    format!("unexpected node `{}`", name.escape_default()),
                )),
            }
        }

        Ok(Self)
    }
}

fn decode_general<S: knuffel::traits::ErrorSpan>(
    node: &knuffel::ast::SpannedNode<S>,
    ctx: &mut knuffel::decode::Context<S>,
    config: &RefCell<Config>,
) -> Result<(), DecodeError<S>> {
    expect_only_children(node, ctx);
    let mut config = config.borrow_mut();
    let general = &mut config.general;
    for child in node.children() {
        match &**child.node_name {
            "hide-cursor" => general.hide_cursor = flag(child, ctx)?,
            "ignore-empty-input" => general.ignore_empty_input = flag(child, ctx)?,
            "fail-timeout-ms" => {
                general.fail_timeout_ms = parse_arg_node("fail-timeout-ms", child, ctx)?
            }
            "clear-input-after-ms" => {
                let ms: u32 = parse_arg_node("clear-input-after-ms", child, ctx)?;
                // A short timer empties the buffer while typing, leaving no way to unlock by
                // password.
                if ms < 1000 {
                    ctx.emit_error(DecodeError::conversion(
                        &child.arguments[0].literal,
                        "must be at least 1000 ms, or the password clears while typing",
                    ));
                }
                general.clear_input_after_ms = ms;
            }
            other => ctx.emit_error(DecodeError::unexpected(
                child,
                "node",
                format!("unexpected node `{}`", other.escape_default()),
            )),
        }
    }
    Ok(())
}

fn decode_auth<S: knuffel::traits::ErrorSpan>(
    node: &knuffel::ast::SpannedNode<S>,
    ctx: &mut knuffel::decode::Context<S>,
    config: &RefCell<Config>,
) -> Result<(), DecodeError<S>> {
    expect_only_children(node, ctx);
    for child in node.children() {
        match &**child.node_name {
            "pam" => {
                let mut service = Some("swaywardlock".to_owned());
                let mut reuse_password = false;
                for arg in &child.arguments {
                    match &*arg.literal {
                        knuffel::ast::Literal::String(s) if &**s == "off" => service = None,
                        _ => ctx.emit_error(DecodeError::unexpected(
                            &arg.literal,
                            "argument",
                            "only \"off\" is accepted here; `pam { off; }` disables PAM",
                        )),
                    }
                }
                // `pam { off; }`, the way `off` is written everywhere else (`animations { off }`).
                for c in child.children() {
                    match &**c.node_name {
                        "off" => {
                            knuffel::decode::check_flag_node(c, ctx);
                            service = None;
                        }
                        "reuse-password" => {
                            knuffel::decode::check_flag_node(c, ctx);
                            reuse_password = true;
                        }
                        other => ctx.emit_error(DecodeError::unexpected(
                            c,
                            "node",
                            format!(
                                "unexpected node `{}`; expected off or reuse-password",
                                other.escape_default()
                            ),
                        )),
                    }
                }
                for (name, val) in &child.properties {
                    match &***name {
                        "service" if service.is_some() => {
                            service = Some(knuffel::traits::DecodeScalar::decode(val, ctx)?)
                        }
                        other => ctx.emit_error(DecodeError::unexpected(
                            name,
                            "property",
                            format!("unexpected property `{other}`"),
                        )),
                    }
                }
                let mut config = config.borrow_mut();
                config.auth.pam_service = service;
                config.auth.pam_reuse_password = reuse_password;
            }
            "fingerprint" => {
                let mut off = false;
                for arg in &child.arguments {
                    match &*arg.literal {
                        knuffel::ast::Literal::String(s) if &**s == "off" => off = true,
                        _ => ctx.emit_error(DecodeError::unexpected(
                            &arg.literal,
                            "argument",
                            "only \"off\" is accepted here; `fingerprint \"off\"` disables it",
                        )),
                    }
                }
                for name in child.properties.keys() {
                    ctx.emit_error(DecodeError::unexpected(
                        name,
                        "property",
                        format!("unexpected property `{}`", name.escape_default()),
                    ));
                }
                let mut fp = super::Fingerprint::default();
                for c in child.children() {
                    match &**c.node_name {
                        "ready-message" => {
                            fp.ready_message = parse_arg_node("ready-message", c, ctx)?
                        }
                        "present-message" => {
                            fp.present_message = parse_arg_node("present-message", c, ctx)?
                        }
                        "retry-delay-ms" => {
                            fp.retry_delay_ms = parse_arg_node("retry-delay-ms", c, ctx)?
                        }
                        other => ctx.emit_error(DecodeError::unexpected(
                            c,
                            "node",
                            format!("unexpected node `{}`", other.escape_default()),
                        )),
                    }
                }
                config.borrow_mut().auth.fingerprint = (!off).then_some(fp);
            }
            other => ctx.emit_error(DecodeError::unexpected(
                child,
                "node",
                format!("unexpected node `{}`", other.escape_default()),
            )),
        }
    }
    Ok(())
}

/// A config file starts from swaywardlock's settings defaults with **no widgets**: a file that
/// defines no widgets gets the default look, any widget replaces the default set entirely.
pub fn parse(path: &Path, text: &str) -> ConfigParseResult<Config, ConfigIncludeError> {
    let start = Config {
        widgets: Vec::new(),
        ..Config::default()
    };
    let res = parse_with_includes::<ConfigPart, Config>(path, text, start);
    let config = res.config.map(|mut config| {
        if config.widgets.is_empty() {
            config.widgets = Config::default().widgets;
        }
        config
    });

    ConfigParseResult {
        config,
        includes: res.includes,
    }
}
