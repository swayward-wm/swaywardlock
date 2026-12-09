//! Reusable KDL `include` machinery parameterized over the caller's root node decoder.
//!
//! `decode_include` and `parse_with_includes` are copied from swayward-config's `decode.rs`
//! (sha in `COPIED.md`), trimmed and parameterized over the caller's root decoder `P` and config
//! state `T`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use knuffel::errors::DecodeError;

use super::copied::error::{ConfigIncludeError, ConfigParseResult};

const RECURSION_LIMIT: u8 = 10;
/// Most files one config may read through `include`. Cycle detection is per path, so a diamond
/// of includes was read once per path through it (10 includes 8 levels deep never finished).
const MAX_INCLUDES: usize = 100;
/// Deepest `{` or `/*` nesting accepted. knuffel's parser recurses per level and overflowed the
/// main thread's stack (an abort, not a config error) at about 300 in a debug build; a 2 MiB
/// thread manages about 50. Real configs nest four or five deep.
const MAX_NESTING: usize = 32;

// Newtypes for putting information into the knuffel context.
/// The directory of the file being decoded; relative paths in it resolve against this.
pub struct BasePath(pub PathBuf);
struct RootBase(PathBuf);
struct Recursion(u8);
#[derive(Default)]
struct Includes(Vec<PathBuf>);
#[derive(Default)]
struct IncludeErrors(Vec<knuffel::Error>);
// Used for recursive include detection.
//
// We don't *need* it because we have a recursion limit, but it makes for nicer error messages.
struct IncludeStack(HashSet<PathBuf>);
/// The root file was too deeply nested to parse; the message to report.
struct TooDeep(String);

/// Wrapper around the caller's root decoder `P` that reports `TooDeep` errors before delegating.
struct Root<P>(PhantomData<P>);

impl<P, S> knuffel::DecodeChildren<S> for Root<P>
where
    P: knuffel::DecodeChildren<S>,
    S: knuffel::traits::ErrorSpan,
{
    fn decode_children(
        nodes: &[knuffel::ast::SpannedNode<S>],
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        if let Some(TooDeep(msg)) = ctx.get::<TooDeep>() {
            let message = msg.clone();
            ctx.emit_error(DecodeError::MissingNode { message });
        }
        P::decode_children(nodes, ctx)?;
        Ok(Self(PhantomData))
    }
}

/// Decode an `include "path" [optional=true]` node, recursively parsing the target file with
/// root decoder `P` and shared state `Rc<RefCell<T>>` stored in `ctx`.
pub fn decode_include<P, T, S>(
    node: &knuffel::ast::SpannedNode<S>,
    ctx: &mut knuffel::decode::Context<S>,
) -> Result<(), DecodeError<S>>
where
    P: knuffel::DecodeChildren<knuffel::span::Span>,
    T: 'static,
    S: knuffel::traits::ErrorSpan,
{
    let mut iter_args = node.arguments.iter();
    let path_val = iter_args.next().ok_or_else(|| {
        DecodeError::missing(node, "additional argument for include path is required")
    })?;
    let path: PathBuf = knuffel::traits::DecodeScalar::decode(path_val, ctx)?;

    if let Some(val) = iter_args.next() {
        ctx.emit_error(DecodeError::unexpected(
            &val.literal,
            "argument",
            "unexpected argument",
        ));
    }

    let mut optional = false;
    for (name, val) in &node.properties {
        match &***name {
            "optional" => optional = knuffel::traits::DecodeScalar::decode(val, ctx)?,
            name_str => ctx.emit_error(DecodeError::unexpected(
                name,
                "property",
                format!("unexpected property `{}`", name_str.escape_default()),
            )),
        }
    }

    for child in node.children() {
        ctx.emit_error(DecodeError::unexpected(
            child,
            "node",
            format!("unexpected node `{}`", child.node_name.escape_default()),
        ));
    }

    let path = if let Ok(rest) = path.strip_prefix("~") {
        let Some(home) = std::env::home_dir() else {
            ctx.emit_error(DecodeError::missing(
                node,
                format!("error retrieving home directory to expand {path:?}"),
            ));
            return Ok(());
        };
        home.join(rest)
    } else {
        ctx.get::<BasePath>().unwrap().0.join(path)
    };

    let recursion = ctx.get::<Recursion>().unwrap().0 + 1;
    if recursion == RECURSION_LIMIT {
        ctx.emit_error(DecodeError::missing(
            node,
            format!(
                "reached the recursion limit; includes cannot be {RECURSION_LIMIT} levels deep"
            ),
        ));
        return Ok(());
    }

    let Some(filename) = path.file_name().and_then(OsStr::to_str) else {
        ctx.emit_error(DecodeError::missing(
            node,
            "include path doesn't have a valid file name",
        ));
        return Ok(());
    };
    let base = path.parent().map(Path::to_path_buf).unwrap_or_default();

    let mut include_stack = ctx.get::<IncludeStack>().unwrap().0.clone();
    if !include_stack.insert(path.to_path_buf()) {
        ctx.emit_error(DecodeError::missing(
            node,
            "recursive include (file includes itself)",
        ));
        return Ok(());
    }

    let includes = ctx.get::<Rc<RefCell<Includes>>>().unwrap().clone();
    if includes.borrow().0.len() >= MAX_INCLUDES {
        ctx.emit_error(DecodeError::missing(
            node,
            format!("too many includes; one config may read at most {MAX_INCLUDES} files"),
        ));
        return Ok(());
    }
    includes.borrow_mut().0.push(path.to_path_buf());
    let include_errors = ctx.get::<Rc<RefCell<IncludeErrors>>>().unwrap().clone();
    let config = ctx.get::<Rc<RefCell<T>>>().unwrap().clone();

    let read = fs::read_to_string(&path).map(|text| (too_deep(&text), text));
    match read {
        Ok((Some(msg), _)) => ctx.emit_error(DecodeError::missing(
            node,
            format!("included config {path:?} is {msg}"),
        )),
        Ok((None, text)) => {
            let root_base = &ctx.get::<RootBase>().unwrap().0;
            let relative_path = path.strip_prefix(root_base).ok().unwrap_or(&path);
            let filename = relative_path.to_str().unwrap_or(filename);

            let part = knuffel::parse_with_context::<Root<P>, knuffel::span::Span, _>(
                filename,
                &text,
                |ctx| {
                    ctx.set(BasePath(base));
                    ctx.set(RootBase(root_base.clone()));
                    ctx.set(Recursion(recursion));
                    ctx.set(includes);
                    ctx.set(include_errors.clone());
                    ctx.set(IncludeStack(include_stack));
                    ctx.set(config);
                },
            );

            if let Err(err) = part {
                include_errors.borrow_mut().0.push(err);
                ctx.emit_error(DecodeError::missing(
                    node,
                    "failed to parse included config",
                ));
            }
        }
        Err(err) if optional && err.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("optional include not found: {path:?}");
        }
        Err(err) => ctx.emit_error(DecodeError::missing(
            node,
            format!("failed to read included config from {path:?}: {err}"),
        )),
    }

    Ok(())
}

/// Whether `b` starts with a KDL newline (knuffel's grammar: LF, CR, FF, NEL, U+2028, U+2029;
/// CR LF counts from its CR).
fn kdl_newline_at(b: &[u8]) -> bool {
    matches!(
        b,
        [b'\n' | b'\r' | 0x0c, ..] | [0xc2, 0x85, ..] | [0xe2, 0x80, 0xa8 | 0xa9, ..]
    )
}

/// The deepest `{ }` or `/* */` nesting in KDL `text`, skipping strings and line comments.
fn nesting_depth(text: &str) -> usize {
    let b = text.as_bytes();
    let (mut braces, mut comments, mut max) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < b.len() {
        let next = b.get(i + 1).copied();
        if comments > 0 {
            match (b[i], next) {
                (b'/', Some(b'*')) => {
                    comments += 1;
                    i += 1;
                }
                (b'*', Some(b'/')) => {
                    comments -= 1;
                    i += 1;
                }
                _ => {}
            }
        } else {
            match (b[i], next) {
                (b'/', Some(b'*')) => {
                    comments = 1;
                    i += 1;
                }
                (b'/', Some(b'/')) => {
                    while i < b.len() && !kdl_newline_at(&b[i..]) {
                        i += 1;
                    }
                }
                (b'r', Some(b'"' | b'#'))
                    if b.get(i + 1 + b[i + 1..].iter().take_while(|&&c| c == b'#').count())
                        == Some(&b'"') =>
                {
                    // Raw string: r"..." or r#"..."#; no escapes.
                    let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
                    let close: Vec<u8> = std::iter::once(b'"')
                        .chain(std::iter::repeat_n(b'#', hashes))
                        .collect();
                    let start = i + 2 + hashes;
                    i = b
                        .get(start..)
                        .and_then(|rest| rest.windows(close.len()).position(|w| w == close))
                        .map_or(b.len(), |p| start + p + close.len() - 1);
                }
                (b'"', _) => {
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                }
                (b'{', _) => braces += 1,
                (b'}', _) => braces = braces.saturating_sub(1),
                _ => {}
            }
        }
        max = max.max(braces).max(comments);
        i += 1;
    }
    max
}

/// A file nested too deeply for the parser's stack, as a message for the user.
fn too_deep(text: &str) -> Option<String> {
    let depth = nesting_depth(text);
    (depth > MAX_NESTING).then(|| {
        format!("nested {depth} levels deep (`{{` or `/*`); at most {MAX_NESTING} allowed")
    })
}

/// Parse KDL `text` from `path` using root decoder `P` and initial state `initial`.
///
/// The decoder `P` can access `Rc<RefCell<T>>` and `BasePath` from the knuffel context, and
/// invoke [`decode_include`] to process `include` directives.
pub fn parse_with_includes<P, T>(
    path: &Path,
    text: &str,
    initial: T,
) -> ConfigParseResult<T, ConfigIncludeError>
where
    P: knuffel::DecodeChildren<knuffel::span::Span>,
    T: 'static,
{
    // Relative image and include paths resolve against this file's directory, so it must be
    // absolute: `-c rel.kdl` has an empty parent, and images load after `-f` has changed the
    // working directory to `/`. The config is parsed before that, against the user's cwd.
    let path = &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let filename = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("config.kdl");

    let config = Rc::new(RefCell::new(initial));
    let includes = Rc::new(RefCell::new(Includes(Vec::new())));
    let include_errors = Rc::new(RefCell::new(IncludeErrors(Vec::new())));
    let include_stack = HashSet::from([path.to_path_buf()]);

    // A file the parser cannot take is reported through the decoder, so the error has the usual
    // type and shape.
    let deep = too_deep(text);
    let text = if deep.is_some() { "" } else { text };

    let part =
        knuffel::parse_with_context::<Root<P>, knuffel::span::Span, _>(filename, text, |ctx| {
            if let Some(msg) = deep {
                ctx.set(TooDeep(msg));
            }
            ctx.set(BasePath(base.clone()));
            ctx.set(RootBase(base));
            ctx.set(Recursion(0));
            ctx.set(includes.clone());
            ctx.set(include_errors.clone());
            ctx.set(IncludeStack(include_stack));
            ctx.set(config.clone());
        });

    let includes = includes.take().0;
    let include_errors = include_errors.take().0;
    let config = part
        .map(|_| {
            Rc::try_unwrap(config)
                .ok()
                .expect("unique config Rc")
                .into_inner()
        })
        .map_err(move |err| ConfigIncludeError {
            main: err,
            includes: include_errors,
        });

    ConfigParseResult { config, includes }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::config::{Background, ImageWidget, Widget};

    #[test]
    fn nesting_depth_skips_strings_and_line_comments() {
        assert_eq!(nesting_depth("a { b { } }"), 2);
        assert_eq!(nesting_depth(r#"a "{{{" { }"#), 1);
        assert_eq!(nesting_depth(r#"a "\"{{" { }"#), 1);
        assert_eq!(nesting_depth("a r#\"{{\"# { }"), 1);
        assert_eq!(nesting_depth("a // {{{\nb { }"), 1);
        assert_eq!(nesting_depth("/* /* */ */ a {}"), 2);
        // An identifier ending in r is not a raw string.
        assert_eq!(nesting_depth("color #fff\nr { a { } }"), 2);
    }

    /// KDL (knuffel's newline()) also ends a line comment at CR, FF, NEL, U+2028 and U+2029;
    /// stopping only at LF hid everything after the comment from the scan.
    #[test]
    fn a_line_comment_ends_at_every_kdl_newline() {
        for nl in [
            "\n", "\r", "\r\n", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}",
        ] {
            assert_eq!(
                nesting_depth(&format!("// x{nl}a {{ b {{ }} }}")),
                2,
                "{nl:?}"
            );
        }
        // Other multi-byte characters do not end it.
        assert_eq!(nesting_depth("// \u{2027}\u{c5} a { b { } }\nc { }"), 1);
    }

    struct WidgetOnlyPart;

    impl<S: knuffel::traits::ErrorSpan> knuffel::DecodeChildren<S> for WidgetOnlyPart {
        fn decode_children(
            nodes: &[knuffel::ast::SpannedNode<S>],
            ctx: &mut knuffel::decode::Context<S>,
        ) -> Result<Self, DecodeError<S>> {
            let widgets = ctx.get::<Rc<RefCell<Vec<Widget>>>>().unwrap().clone();
            for node in nodes {
                match &**node.node_name {
                    "background" => {
                        let bg: Background = knuffel::Decode::decode_node(node, ctx)?;
                        widgets.borrow_mut().push(Widget::Background(bg));
                    }
                    "image" => {
                        let img: ImageWidget = knuffel::Decode::decode_node(node, ctx)?;
                        widgets.borrow_mut().push(Widget::Image(img));
                    }
                    "include" => decode_include::<WidgetOnlyPart, Vec<Widget>, S>(node, ctx)?,
                    other => ctx.emit_error(DecodeError::unexpected(
                        node,
                        "node",
                        format!("unexpected node `{other}`"),
                    )),
                }
            }
            Ok(Self)
        }
    }

    /// Relative asset paths (`background.path`, `image.path`) resolve against the declaring
    /// file's `BasePath` at parse time, even when the widget comes from an included file in a
    /// different directory.
    #[test]
    fn relative_asset_paths_resolve_against_declaring_file_across_include() {
        let dir = tempfile::tempdir().unwrap();
        let theme_dir = dir.path().join("themes/dark");
        fs::create_dir_all(&theme_dir).unwrap();

        let included = theme_dir.join("look.kdl");
        fs::write(
            &included,
            r#"
            background { path "wall.png"; }
            image { path "icons/avatar.png"; }
            "#,
        )
        .unwrap();

        let main_path = dir.path().join("config.kdl");
        let main_text = r#"
            include "themes/dark/look.kdl"
            background { path "root-wall.png"; }
        "#;

        let res =
            parse_with_includes::<WidgetOnlyPart, Vec<Widget>>(&main_path, main_text, Vec::new());
        let widgets = res.config.expect("parse succeeded");
        assert_eq!(res.includes, vec![included]);
        assert_eq!(widgets.len(), 3);

        let Widget::Background(ref bg_inc) = widgets[0] else {
            panic!("expected included background");
        };
        assert_eq!(
            bg_inc.path.as_deref(),
            Some(theme_dir.join("wall.png").as_path())
        );

        let Widget::Image(ref img_inc) = widgets[1] else {
            panic!("expected included image");
        };
        assert_eq!(img_inc.path, theme_dir.join("icons/avatar.png"));

        let Widget::Background(ref bg_root) = widgets[2] else {
            panic!("expected root background");
        };
        assert_eq!(
            bg_root.path.as_deref(),
            Some(dir.path().join("root-wall.png").as_path())
        );
    }
}
