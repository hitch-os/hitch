//! Form state, validation, and keyboard/mouse interaction for `hitch-setup`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    FullName,
    Username,
    Hostname,
    Password,
    Confirm,
    Submit,
}

impl Field {
    pub fn next(self) -> Self {
        match self {
            Self::FullName => Self::Username,
            Self::Username => Self::Hostname,
            Self::Hostname => Self::Password,
            Self::Password => Self::Confirm,
            Self::Confirm => Self::Submit,
            Self::Submit => Self::FullName,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::FullName => Self::Submit,
            Self::Username => Self::FullName,
            Self::Hostname => Self::Username,
            Self::Password => Self::Hostname,
            Self::Confirm => Self::Password,
            Self::Submit => Self::Confirm,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Tab,
    BackTab,
    Up,
    Down,
    Enter,
    TogglePassword,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, Default)]
pub struct HitRegions {
    pub full_name: Rect,
    pub username: Rect,
    pub hostname: Rect,
    pub password: Rect,
    pub confirm: Rect,
    pub toggle_pw: Rect,
    pub submit: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    Submit,
}

#[derive(Debug, Clone)]
pub struct FormState {
    pub full_name: String,
    pub username: String,
    pub hostname: String,
    pub initial_hostname: String,
    pub password: String,
    pub confirm: String,
    pub show_password: bool,
    pub focus: Field,
    pub error: Option<String>,
    pub user_edited_username: bool,
    pub done: Option<DoneState>,
    pub mouse: Option<(f32, f32)>,
}

#[derive(Debug, Clone)]
pub struct DoneState {
    pub display_name: String,
    pub username: String,
}

impl FormState {
    pub fn new(current_hostname: String) -> Self {
        Self {
            full_name: String::new(),
            username: String::new(),
            hostname: current_hostname.clone(),
            initial_hostname: current_hostname,
            password: String::new(),
            confirm: String::new(),
            show_password: false,
            focus: Field::FullName,
            error: None,
            user_edited_username: false,
            done: None,
            mouse: None,
        }
    }

    pub fn handle_key(&mut self, key: Key) -> Action {
        if self.done.is_some() {
            return Action::None;
        }
        match key {
            Key::Tab | Key::Down => {
                self.focus = self.focus.next();
                Action::Redraw
            }
            Key::BackTab | Key::Up => {
                self.focus = self.focus.prev();
                Action::Redraw
            }
            Key::TogglePassword => {
                self.show_password = !self.show_password;
                Action::Redraw
            }
            Key::Enter => match self.focus {
                Field::Submit | Field::Confirm => Action::Submit,
                other => {
                    self.focus = other.next();
                    Action::Redraw
                }
            },
            Key::Backspace => {
                let changed = match self.focus {
                    Field::FullName => {
                        let popped = self.full_name.pop().is_some();
                        if popped && !self.user_edited_username {
                            self.username = suggest_username(&self.full_name);
                        }
                        popped
                    }
                    Field::Username => {
                        let popped = self.username.pop().is_some();
                        if self.username.is_empty() {
                            self.user_edited_username = false;
                        }
                        popped
                    }
                    Field::Hostname => self.hostname.pop().is_some(),
                    Field::Password => self.password.pop().is_some(),
                    Field::Confirm => self.confirm.pop().is_some(),
                    Field::Submit => false,
                };
                if changed {
                    self.error = None;
                    Action::Redraw
                } else {
                    Action::None
                }
            }
            Key::Char(c) => {
                if c.is_control() {
                    return Action::None;
                }
                match self.focus {
                    Field::FullName => {
                        if self.full_name.chars().count() < 64 {
                            self.full_name.push(c);
                            if !self.user_edited_username {
                                self.username = suggest_username(&self.full_name);
                            }
                            self.error = None;
                            Action::Redraw
                        } else {
                            Action::None
                        }
                    }
                    Field::Username => {
                        if self.username.len() < 32 && c.is_ascii() {
                            self.username.push(c.to_ascii_lowercase());
                            self.user_edited_username = true;
                            self.error = None;
                            Action::Redraw
                        } else {
                            Action::None
                        }
                    }
                    Field::Hostname => {
                        if self.hostname.len() < 63 && c.is_ascii() {
                            self.hostname.push(c);
                            self.error = None;
                            Action::Redraw
                        } else {
                            Action::None
                        }
                    }
                    Field::Password => {
                        if self.password.len() < 128 {
                            self.password.push(c);
                            self.error = None;
                            Action::Redraw
                        } else {
                            Action::None
                        }
                    }
                    Field::Confirm => {
                        if self.confirm.len() < 128 {
                            self.confirm.push(c);
                            self.error = None;
                            Action::Redraw
                        } else {
                            Action::None
                        }
                    }
                    Field::Submit => {
                        if c == ' ' {
                            Action::Submit
                        } else {
                            Action::None
                        }
                    }
                }
            }
        }
    }

    pub fn handle_click(&mut self, x: f32, y: f32, regions: &HitRegions) -> Action {
        if self.done.is_some() {
            return Action::None;
        }
        if regions.full_name.contains(x, y) {
            self.focus = Field::FullName;
            return Action::Redraw;
        }
        if regions.username.contains(x, y) {
            self.focus = Field::Username;
            return Action::Redraw;
        }
        if regions.hostname.contains(x, y) {
            self.focus = Field::Hostname;
            return Action::Redraw;
        }
        if regions.password.contains(x, y) {
            self.focus = Field::Password;
            return Action::Redraw;
        }
        if regions.confirm.contains(x, y) {
            self.focus = Field::Confirm;
            return Action::Redraw;
        }
        if regions.toggle_pw.contains(x, y) {
            self.show_password = !self.show_password;
            return Action::Redraw;
        }
        if regions.submit.contains(x, y) {
            self.focus = Field::Submit;
            return Action::Submit;
        }
        Action::None
    }

    pub fn validate(&self) -> Result<(), (Field, String)> {
        let name = self.full_name.trim();
        if !valid_full_name(name) {
            return Err((
                Field::FullName,
                "Please leave out ':' and ',' in your name.".to_string(),
            ));
        }
        let user = self.username.trim();
        if !valid_username(user) {
            return Err((
                Field::Username,
                "Username must start with a lowercase letter and use a-z, 0-9, '-' or '_'."
                    .to_string(),
            ));
        }
        let host = self.hostname.trim();
        if !valid_hostname(host) {
            return Err((
                Field::Hostname,
                "Computer name may use letters, digits, and '-' (not at the start or end)."
                    .to_string(),
            ));
        }
        if self.password.is_empty() {
            return Err((Field::Password, "Password cannot be empty.".to_string()));
        }
        if self.password != self.confirm {
            return Err((Field::Confirm, "Passwords do not match.".to_string()));
        }
        Ok(())
    }
}

/// "Ada Lovelace" -> "ada"
pub fn suggest_username(name: &str) -> String {
    let first = name.split_whitespace().next().unwrap_or("");
    let cleaned: String = first
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    if cleaned
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
    {
        cleaned
    } else {
        String::new()
    }
}

pub fn valid_full_name(s: &str) -> bool {
    !s.contains(':') && !s.contains(',') && !s.contains('\n')
}

pub fn valid_username(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub fn valid_hostname(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_name_suggests_username_until_overridden() {
        let mut s = FormState::new("hitch".into());
        for c in "Ada Lovelace".chars() {
            s.handle_key(Key::Char(c));
        }
        assert_eq!(s.username, "ada");
        s.handle_key(Key::Tab);
        assert_eq!(s.focus, Field::Username);
        s.handle_key(Key::Char('2'));
        assert_eq!(s.username, "ada2");
        assert!(s.user_edited_username);

        s.handle_key(Key::BackTab);
        s.handle_key(Key::Char('!'));
        assert_eq!(s.username, "ada2");
    }

    #[test]
    fn validation_catches_invalid_fields() {
        let mut s = FormState::new("hitch".into());
        s.full_name = "Ada".into();
        s.username = "ada".into();
        s.hostname = "-bad".into();
        s.password = "secret".into();
        s.confirm = "secret".into();
        assert_eq!(s.validate().unwrap_err().0, Field::Hostname);

        s.hostname = "ada-laptop".into();
        s.confirm = "other".into();
        assert_eq!(s.validate().unwrap_err().0, Field::Confirm);

        s.confirm = "secret".into();
        assert!(s.validate().is_ok());
    }
}
