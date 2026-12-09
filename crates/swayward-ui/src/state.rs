//! Role-agnostic authentication and input state view for rendering widgets.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthState {
    #[default]
    Idle,
    Validating,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputState {
    #[default]
    Idle,
    Clear,
    Letter,
    Backspace,
    Neutral,
}

/// Read-only view of authentication and input state for rendering widgets (`input-field`,
/// `ring-indicator`). Decouples `swayward-ui` from `swaywardlock`'s `LockState` and
/// `swaywardgreet`'s greeter state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthView<'a> {
    pub auth: AuthState,
    pub input: InputState,
    /// Position of the typing highlight; 2048 = one full turn (swaylock's `highlight_start`).
    pub highlight_start: u32,
    /// Number of characters typed, for password dots.
    pub password_len: usize,
    pub failed_attempts: u32,
    pub caps_lock: bool,
    pub num_lock: bool,
    /// Counts accepted key presses that changed the buffer (for `hide-input` recolouring).
    pub keystrokes: u64,
    /// Active keyboard layout name, if any.
    pub layout_name: Option<&'a str>,
    /// Whether the keymap has more than one layout (for `ShowLayout::Auto`).
    pub has_multiple_layouts: bool,
    /// Optional prompt template replacing the input field's idle placeholder (e.g. `"$PAMPROMPT"`
    /// on a follow-up PAM question, or a greeter prompt).
    pub prompt_override: Option<&'a str>,
    /// Whether the input field currently has keyboard focus (`true` in `swaywardlock`; `false`
    /// dims/unfocuses the input field cleanly when focus moves to another control).
    pub focused: bool,
    /// Plaintext to display directly in the input field instead of dots (for non-secret PAM
    /// prompts or manual username entry). When `Some(text)`, `dots` is 0 and `hide-input` is off.
    pub visible_text: Option<&'a str>,
}

impl Default for AuthView<'_> {
    fn default() -> Self {
        Self {
            auth: AuthState::Idle,
            input: InputState::Idle,
            highlight_start: 0,
            password_len: 0,
            failed_attempts: 0,
            caps_lock: false,
            num_lock: false,
            keystrokes: 0,
            layout_name: None,
            has_multiple_layouts: false,
            prompt_override: None,
            focused: true,
            visible_text: None,
        }
    }
}
