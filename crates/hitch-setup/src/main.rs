//! `hitch-setup`: fullscreen framebuffer first-boot account setup for Hitch drives.
//!
//! Invoked by `/usr/lib/hitch/hitch-account` on Linux virtual consoles (`/dev/tty1`) before the
//! display manager starts. If `/dev/fb0` or a system font is unavailable (e.g., serial console or
//! headless server), exits non-zero so `hitch-account` seamlessly falls back to the text prompt.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod render;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod state;

#[cfg(target_os = "linux")]
mod drm;
#[cfg(target_os = "linux")]
mod linux;

use std::process::ExitCode;

fn read_os_name() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let product = std::fs::read_to_string("/etc/hitch/system-name").ok();
    os_name(&text, product.as_deref())
}

/// PRETTY_NAME from os-release, with its NAME swapped for `product` (what the builder found
/// on the ISO): Ubuntu's flavours keep Ubuntu's os-release, so "Ubuntu 26.04.1 LTS" on
/// Lubuntu becomes "Lubuntu 26.04.1 LTS".
fn os_name(os_release: &str, product: Option<&str>) -> Option<String> {
    let field = |key: &str| {
        os_release.lines().find_map(|l| {
            let v = l.strip_prefix(key)?.strip_prefix('=')?;
            let v = v.trim().trim_matches('"').trim();
            (!v.is_empty()).then(|| v.to_string())
        })
    };
    let pretty = field("PRETTY_NAME")?;
    let product = product
        .map(str::trim)
        .filter(|p| !p.is_empty() && p.len() <= 64);
    // Only Ubuntu's flavours (Lubuntu, Kubuntu, Ubuntu Studio, ...): other systems name
    // themselves in os-release, and their ISO may spell it differently.
    if let (Some(product), Some(name)) = (product, field("NAME"))
        && name == "Ubuntu"
        && product != name
        && product.to_ascii_lowercase().contains("ubuntu")
        && let Some(rest) = pretty.strip_prefix(&name)
        && rest.starts_with(' ')
    {
        return Some(format!("{product}{rest}"));
    }
    Some(pretty)
}

fn read_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hitch".to_string())
}

#[cfg(target_os = "linux")]
fn run() -> anyhow::Result<()> {
    use std::path::Path;
    use std::time::Duration;

    use anyhow::Context;
    use tiny_skia::Pixmap;

    use crate::linux::{Input, InputEvent, Screen, TtyGuard};
    use crate::render::{Fonts, draw};
    use crate::state::{Action, DoneState, Field, FormState};

    if !Path::new(linux::MARK).exists() {
        return Ok(());
    }
    linux::undo_pending();

    let fonts = Fonts::load_system()?;
    let mut fb = Screen::open()?;
    linux::note(&format!(
        "drawing on {} ({}x{})",
        fb.kind, fb.width, fb.height
    ));
    let _tty = TtyGuard::enter(0)?;
    let mut input = Input::open(0);

    let os_name = read_os_name();
    let mut state = FormState::new(read_hostname());
    let mut pixmap = Pixmap::new(fb.width, fb.height).context("pixmap allocation failed")?;

    let mut regions = draw(&mut pixmap, &fonts, &state, os_name.as_deref());
    fb.present(&pixmap);

    loop {
        let events = input.next_events(250);
        if events.is_empty() {
            continue;
        }
        let mut action = Action::None;
        for ev in events {
            match ev {
                InputEvent::Key(k) => {
                    let a = state.handle_key(k);
                    if a == Action::Submit {
                        action = Action::Submit;
                        break;
                    } else if a == Action::Redraw {
                        action = Action::Redraw;
                    }
                }
                InputEvent::MouseMove(dx, dy) => {
                    let (cx, cy) = state
                        .mouse
                        .unwrap_or((fb.width as f32 * 0.5, fb.height as f32 * 0.5));
                    let nx = (cx + dx as f32).clamp(0.0, (fb.width.saturating_sub(1)) as f32);
                    let ny = (cy + dy as f32).clamp(0.0, (fb.height.saturating_sub(1)) as f32);
                    state.mouse = Some((nx, ny));
                    if action == Action::None {
                        action = Action::Redraw;
                    }
                }
                InputEvent::MouseLeftClick => {
                    if let Some((mx, my)) = state.mouse {
                        let a = state.handle_click(mx, my, &regions);
                        if a == Action::Submit {
                            action = Action::Submit;
                            break;
                        } else if a == Action::Redraw {
                            action = Action::Redraw;
                        }
                    }
                }
            }
        }

        if action == Action::Submit {
            match state.validate() {
                Err((field, msg)) => {
                    state.focus = field;
                    state.error = Some(msg);
                    action = Action::Redraw;
                }
                Ok(()) => {
                    let user = state.username.trim().to_string();
                    if linux::user_exists(&user) {
                        state.focus = Field::Username;
                        state.error =
                            Some(format!("'{user}' is taken by the system; pick another."));
                        action = Action::Redraw;
                    } else {
                        let name = state.full_name.trim().to_string();
                        let host = state.hostname.trim().to_string();
                        linux::apply_hostname(&host, &state.initial_hostname);
                        match linux::create_account(&name, &user, &state.password) {
                            Ok(()) => {
                                linux::note(&format!("created the account {user}"));
                                state.password.clear();
                                state.confirm.clear();
                                state.done = Some(DoneState {
                                    display_name: if name.is_empty() { user.clone() } else { name },
                                    username: user,
                                });
                                draw(&mut pixmap, &fonts, &state, os_name.as_deref());
                                fb.present(&pixmap);
                                std::thread::sleep(Duration::from_millis(1600));
                                return Ok(());
                            }
                            Err(e) => {
                                linux::log_line(&format!("create_account failed: {e:#}"));
                                state.error =
                                    Some("Could not create the account; please try again.".into());
                                action = Action::Redraw;
                            }
                        }
                    }
                }
            }
        }

        if action == Action::Redraw {
            regions = draw(&mut pixmap, &fonts, &state, os_name.as_deref());
            fb.present(&pixmap);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run() -> anyhow::Result<()> {
    let _ = (read_os_name(), read_hostname());
    anyhow::bail!("hitch-setup framebuffer mode only runs on Linux");
}

fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("hitch-setup {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hitch-setup: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::os_name;

    const UBUNTU: &str =
        "PRETTY_NAME=\"Ubuntu 26.04.1 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\n";

    #[test]
    fn a_flavour_is_named_on_its_own_os_release() {
        assert_eq!(
            os_name(UBUNTU, Some("Lubuntu\n")).unwrap(),
            "Lubuntu 26.04.1 LTS"
        );
        assert_eq!(
            os_name(UBUNTU, Some("Ubuntu Studio")).unwrap(),
            "Ubuntu Studio 26.04.1 LTS"
        );
        assert_eq!(
            os_name(UBUNTU, Some("Ubuntu")).unwrap(),
            "Ubuntu 26.04.1 LTS"
        );
        assert_eq!(os_name(UBUNTU, None).unwrap(), "Ubuntu 26.04.1 LTS");
        // A PRETTY_NAME that doesn't start with NAME is kept.
        let mint = "PRETTY_NAME=\"Linux Mint 22.3\"\nNAME=\"Linux Mint\"\n";
        assert_eq!(
            os_name(mint, Some("Linux Mint")).unwrap(),
            "Linux Mint 22.3"
        );
        let pop = "PRETTY_NAME=\"Pop!_OS 24.04 LTS\"\nNAME=\"Pop!_OS\"\n";
        assert_eq!(os_name(pop, Some("Pop_OS")).unwrap(), "Pop!_OS 24.04 LTS");
        assert_eq!(
            os_name(UBUNTU, Some("Zorin OS")).unwrap(),
            "Ubuntu 26.04.1 LTS"
        );
        assert!(os_name("NAME=x\n", None).is_none());
    }
}
