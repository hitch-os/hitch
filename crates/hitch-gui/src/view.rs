//! The six screens, laid out like the mockups (1100×640).

use crate::anim::{alpha, mix};
use crate::chrome;
use crate::model::{Accounts, Screen, Source, Tab, drive_blocker};
use crate::progress::DriveState;
use crate::reveal::reveal;
use crate::style::{self, BORDER, FAINT, INK, MEDIUM, MUTED, SEMIBOLD, TEAL, WHITE};
use crate::{App, Message};
use hitch_core::{Drive, InstallMode, SecureBoot};
use iced::widget::{
    Column, Row, button, checkbox, column, container, progress_bar, row, scrollable, space, svg,
    text, text_input,
};
use iced::{Alignment, Element, Length, Padding};

const WORDMARK: &[u8] = include_bytes!("../../../assets/brand/wordmark/hitch-wordmark-ink.svg");

type E<'a> = Element<'a, Message>;

pub fn view(app: &App) -> E<'_> {
    let w = &app.wizard;
    let body = match w.screen {
        Screen::System => system(app),
        Screen::Drives => drives(app),
        Screen::Options => options(app),
        Screen::Review => review(app),
        Screen::Progress => progress(app),
        Screen::Done => done(app),
    };
    let mut stack = Column::new()
        .push(chrome::title_bar(header(app), app.maximized))
        .height(Length::Fill);
    if !matches!(w.screen, Screen::Progress | Screen::Done) {
        if let Some(banner) = update_banner(app) {
            stack = stack.push(banner);
        } else if let Some(banner) = stray_banner(app) {
            stack = stack.push(banner);
        }
    }
    stack = stack.push(enter(app, body));
    let page = container(stack)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(style::page);
    chrome::frame(page.into(), app.maximized)
}

/// The AppImage copy from install.sh, which the app menu opens instead of this package.
fn stray_banner(app: &App) -> Option<E<'_>> {
    let s = app.stray.as_ref()?;
    let message = match &app.stray_error {
        Some(e) => format!("Could not remove the AppImage copy: {e}"),
        None => format!(
            "An AppImage copy of Hitch ({}) opens from the app menu instead of this one.",
            s.exe.display()
        ),
    };
    let bar = row![
        text(message).size(13).font(MEDIUM).color(INK),
        space::horizontal(),
        button(text("Remove it").size(12).font(SEMIBOLD))
            .padding([4, 12])
            .style(style::primary)
            .on_press(Message::RemoveStray),
        button(text("Not now").size(12).font(MEDIUM))
            .padding([4, 10])
            .style(style::link)
            .on_press(Message::DismissStray),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    Some(banner_box(bar.into()))
}

fn update_banner(app: &App) -> Option<E<'_>> {
    use crate::update::State;
    let bar: E<'_> = match &app.update_state {
        State::Idle => return None,
        State::Available(u) => row![
            text(format!("Hitch {} is available", u.tag))
                .size(13)
                .font(SEMIBOLD)
                .color(INK),
            space::horizontal(),
            button(text("Update now").size(12).font(SEMIBOLD))
                .padding([4, 12])
                .style(style::primary)
                .on_press(Message::ApplyUpdate),
            button(
                text(format!("Channel: {}", app.update_prefs.channel.label()))
                    .size(12)
                    .font(MEDIUM)
            )
            .padding([4, 10])
            .style(style::link)
            .on_press(Message::ToggleUpdateChannel),
            button(text("Turn off").size(12).font(MEDIUM))
                .padding([4, 10])
                .style(style::link)
                .on_press(Message::DisableUpdates),
            button(text("×").size(14).font(MEDIUM))
                .padding([2, 8])
                .style(style::link)
                .on_press(Message::DismissUpdate),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
        State::Updating(p) => {
            use crate::update::Stage;
            let status_label = match p.stage {
                Stage::Checking => format!("Checking Hitch {} release checksums…", p.tag),
                Stage::Downloading => format!("Downloading Hitch {}…", p.tag),
                Stage::Verifying => format!("Verifying Hitch {} SHA-256…", p.tag),
                Stage::Installing => format!("Starting Hitch {} update…", p.tag),
            };
            let detail = match (p.stage, p.total) {
                (Stage::Downloading, Some(t)) if t > 0 => {
                    let pct = ((p.done as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as u32;
                    format!(
                        "{:.1} / {:.1} MB ({pct}%)",
                        p.done as f64 / (1024.0 * 1024.0),
                        t as f64 / (1024.0 * 1024.0),
                    )
                }
                (Stage::Downloading, None) if p.done > 0 => {
                    format!("{:.1} MB", p.done as f64 / (1024.0 * 1024.0))
                }
                (Stage::Verifying, _) => "Checking integrity".into(),
                (Stage::Installing, _) => "Almost ready".into(),
                _ => String::new(),
            };
            column![
                row![
                    text(status_label).size(13).font(MEDIUM).color(INK),
                    space::horizontal(),
                    text(detail).size(12).color(MUTED),
                ]
                .align_y(Alignment::Center),
                bar(p.fraction(), TEAL, 6.0),
            ]
            .spacing(6)
            .into()
        }
        State::RestartReady(tag, path) => row![
            text(format!("Hitch {tag} is ready — restart to use it"))
                .size(13)
                .font(SEMIBOLD)
                .color(INK),
            space::horizontal(),
            button(text("Restart").size(12).font(SEMIBOLD))
                .padding([4, 12])
                .style(style::primary)
                .on_press(Message::RestartApp(path.clone())),
            button(text("Later").size(12).font(MEDIUM))
                .padding([4, 10])
                .style(style::link)
                .on_press(Message::DismissUpdate),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
        State::Error(err) => row![
            text(format!("Update failed: {err}"))
                .size(13)
                .font(MEDIUM)
                .color(INK),
            space::horizontal(),
            button(text("×").size(14).font(MEDIUM))
                .padding([2, 8])
                .style(style::link)
                .on_press(Message::DismissUpdate),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
    };
    Some(banner_box(bar))
}

/// A banner's card under the title bar.
fn banner_box(bar: E<'_>) -> E<'_> {
    let card = container(bar)
        .width(Length::Fill)
        .padding([10, 16])
        .style(style::panel);
    container(card)
        .width(Length::Fill)
        .padding(Padding::from([0, 28]).top(12))
        .into()
}

/// A screen coming in: it slides a little from the side it comes from (right when moving on,
/// left when going back) and fades up from the page colour. Drawing only; layout is fixed.
fn enter<'a>(app: &App, body: E<'a>) -> E<'a> {
    let t = app.motion.screen.value(app.motion.now);
    let dx = 36.0 * app.motion.direction;
    reveal(t, iced::Vector::new(dx, 0.0), style::PAPER, body).into()
}

/// Content that rises into place and fades in as `t` goes 0 → 1 (list items, cards).
fn rise<'a>(t: f32, content: impl Into<E<'a>>) -> E<'a> {
    reveal(t, iced::Vector::new(0.0, 14.0), style::PAPER, content).into()
}

fn scroll<'a>(content: impl Into<E<'a>>) -> scrollable::Scrollable<'a, Message> {
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6)
                .scroller_width(6)
                .spacing(10),
        ))
        .style(style::scroll)
}

fn wordmark() -> E<'static> {
    svg(svg::Handle::from_memory(WORDMARK))
        .width(64)
        .height(23)
        .into()
}

fn header(app: &App) -> E<'_> {
    let current = app.wizard.screen;
    let mut steps = Row::new()
        .spacing(if app.narrow { 18 } else { 28 })
        .align_y(Alignment::End);
    if !matches!(current, Screen::Progress | Screen::Done) {
        let t = app.motion.screen.value(app.motion.now);
        for (i, (s, label)) in Screen::STEPS.iter().enumerate() {
            let on = *s == current;
            let item = row![
                text(format!("{}", i + 1))
                    .size(13)
                    .font(MEDIUM)
                    .color(FAINT),
                text(*label)
                    .size(13)
                    .font(if on { SEMIBOLD } else { style::MEDIUM })
                    .color(if on { mix(FAINT, INK, t) } else { FAINT }),
            ]
            .spacing(6);
            // The current step's underline grows out from its middle.
            let grown = if on {
                (t * 1000.0).round().max(1.0) as u16
            } else {
                1
            };
            let side = (1000 - grown.min(1000)) / 2 + 1;
            let bar = container(space())
                .width(Length::FillPortion(grown))
                .height(2)
                .style(move |_| container::Style {
                    background: on.then_some(TEAL.into()),
                    ..container::Style::default()
                });
            let underline = row![
                space().width(Length::FillPortion(side)),
                bar,
                space().width(Length::FillPortion(side))
            ]
            .width(Length::Fill);
            steps = steps.push(column![item, underline].spacing(5).width(Length::Shrink));
        }
    }
    let mut right = Row::new().spacing(10).align_y(Alignment::Center);
    // Screenshots for the website leave out the demo badge and the version: the page
    // outlives any one release.
    let shots = app.shots.is_some();
    if app.demo && !shots {
        right = right.push(
            container(
                text(if app.narrow {
                    "Demo"
                } else {
                    "Demo — no drive is touched"
                })
                .size(12)
                .font(MEDIUM),
            )
            .padding([4, 10])
            .style(style::tinted(style::WARN_TINT)),
        );
    }
    let version_el: E<'_> = if app.update_kind.can_self_update() {
        let ch = if !app.update_prefs.enabled {
            "Updates off"
        } else {
            app.update_prefs.channel.label()
        };
        button(
            text(format!("v{} · {ch}", crate::update::current_version()))
                .size(12)
                .font(MEDIUM)
                .color(FAINT),
        )
        .padding([2, 6])
        .style(style::link)
        .on_press(Message::ToggleUpdateChannel)
        .into()
    } else {
        text(format!("v{}", crate::update::current_version()))
            .size(12)
            .font(MEDIUM)
            .color(FAINT)
            .into()
    };
    if !shots {
        right = right.push(container(version_el).padding(Padding::new(0.0).top(3)));
    }
    row![
        row![wordmark(), steps]
            .spacing(if app.narrow { 28 } else { 40 })
            .align_y(Alignment::Center),
        space::horizontal(),
        right
    ]
    .align_y(Alignment::Center)
    .padding(Padding::new(0.0).top(20).left(28).right(12))
    .into()
}

fn title<'a>(h: impl text::IntoFragment<'a>, sub: impl text::IntoFragment<'a>) -> E<'a> {
    column![
        text(h).size(26).font(SEMIBOLD),
        text(sub).size(14).color(MUTED),
    ]
    .spacing(4)
    .into()
}

fn context_line(app: &App) -> String {
    let w = &app.wizard;
    let name = w.subject();
    match w.selected.len() {
        0 => name.to_string(),
        1 => format!("{name} · 1 drive"),
        n => format!("{name} · {n} drives"),
    }
}

fn footer<'a>(left: E<'a>, buttons: Vec<E<'a>>) -> E<'a> {
    let mut r = Row::new().spacing(10).align_y(Alignment::Center);
    r = r.push(left).push(space::horizontal());
    for b in buttons {
        r = r.push(b);
    }
    r.padding([18, 28]).into()
}

fn primary<'a>(label: &'a str, msg: Option<Message>) -> E<'a> {
    button(text(label).size(14).font(SEMIBOLD))
        .padding([11, 22])
        .style(style::primary)
        .on_press_maybe(msg)
        .into()
}

fn secondary<'a>(label: &'a str, msg: Message) -> E<'a> {
    button(text(label).size(14).font(MEDIUM))
        .padding([11, 20])
        .style(style::secondary)
        .on_press(msg)
        .into()
}

/// The note left of the footer buttons: why Next is blocked, or a quiet hint.
fn hint<'a>(app: &'a App, otherwise: &'a str) -> E<'a> {
    match app.wizard.blocker() {
        Some(b) => text(b).size(12).color(style::DANGER).into(),
        None => text(otherwise).size(12).color(MUTED).into(),
    }
}

fn next_msg(app: &App) -> Option<Message> {
    app.wizard.blocker().is_none().then_some(Message::Next)
}

/// About how wide `s` is drawn, at `per_char` pixels a character.
fn text_px(s: &str, per_char: f32) -> f32 {
    s.chars().count() as f32 * per_char
}

fn main_area<'a>(content: impl Into<E<'a>>) -> E<'a> {
    container(content)
        .padding(Padding::from([24, 28]).bottom(0))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

// --- 1. System ---------------------------------------------------------------------------

fn system(app: &App) -> E<'_> {
    let w = &app.wizard;
    let seg = |label: &'static str, tab: Tab| {
        button(
            text(label)
                .size(13)
                .font(if w.tab == tab { SEMIBOLD } else { MEDIUM }),
        )
        .padding([7, 16])
        .style(style::segment(w.tab == tab))
        .on_press(Message::Tab(tab))
    };
    let tabs = container(row![
        seg("Linux", Tab::Linux),
        seg("Windows To Go", Tab::Windows)
    ])
    .padding(3)
    .style(style::segment_track);
    let search = text_input("Search systems", &w.search)
        .on_input(Message::Search)
        .size(13)
        .padding([9, 12])
        .width(if app.narrow { Length::Fill } else { 200.into() })
        .style(style::input);
    let heading = title(
        "What do you want to install?",
        "Pick a system, or drop an ISO anywhere on this window.",
    );
    // Narrow: the tabs and search go under the heading.
    let top: E<'_> = if app.narrow {
        column![
            heading,
            row![tabs, search].spacing(12).align_y(Alignment::Center)
        ]
        .spacing(14)
        .into()
    } else {
        row![heading, space::horizontal(), tabs, search]
            .spacing(12)
            .align_y(Alignment::Center)
            .into()
    };

    let entries = w.entries();
    let mut grid = Column::new().spacing(14);
    let mut grid_index = 0;
    let use_family_columns =
        w.tab == Tab::Linux && !app.narrow && w.search.trim().is_empty() && !entries.is_empty();
    if use_family_columns {
        let columns = linux_columns(&entries);
        let max_rows = columns.iter().map(Vec::len).max().unwrap_or(0);
        for row_idx in 0..max_rows {
            let mut r = Row::new().spacing(14);
            for col in &columns {
                if let Some(e) = col.get(row_idx) {
                    let i = grid_index;
                    grid_index += 1;
                    r = r.push(
                        container(rise(app.motion.stagger(i), card(app, e)))
                            .width(Length::FillPortion(1)),
                    );
                } else {
                    r = r.push(space().width(Length::FillPortion(1)));
                }
            }
            grid = grid.push(r);
        }
    } else {
        let cols = if app.narrow { 3 } else { 4 };
        for chunk in entries.chunks(cols) {
            let mut r = Row::new().spacing(14);
            for e in chunk {
                let i = grid_index;
                grid_index += 1;
                r = r.push(
                    container(rise(app.motion.stagger(i), card(app, e)))
                        .width(Length::FillPortion(1)),
                );
            }
            for _ in chunk.len()..cols {
                r = r.push(space().width(Length::FillPortion(1)));
            }
            grid = grid.push(r);
        }
    }
    if entries.is_empty() {
        grid = grid.push(text("No system matches that search.").size(14).color(MUTED));
    }

    let selected = w
        .picked_entry()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| "Nothing yet".into());
    let source_choice = |label: String, on: bool, msg: Option<Message>| {
        button(text(label).size(13).font(MEDIUM))
            .padding([10, 14])
            .style(style::choice(on))
            .on_press_maybe(msg)
    };
    let iso_label = match &w.source {
        Source::Iso(Some(p)) => format!(
            "ISO: {}",
            p.file_name().unwrap_or_default().to_string_lossy()
        ),
        _ => "Use my ISO…".into(),
    };
    // A distro with flavours or releases: they are picked here; the grid shows one card.
    let picker = |items: Vec<Flavour>, width: f32| -> E<'_> {
        let current = items
            .iter()
            .find(|f| w.picked.as_deref() == Some(f.id.as_str()))
            .cloned();
        crate::picker::picker(items, current, |f: Flavour| Message::Pick(f.id))
            .text_size(14.0)
            .padding([6, 10])
            .width(if app.narrow {
                Length::Fill
            } else {
                width.into()
            })
            .menu_height(320.0)
            .into()
    };
    let (editions, releases) = match w.picked_entry() {
        Some(e) => (w.editions_in_group(e), w.releases_of(e)),
        None => (Vec::new(), Vec::new()),
    };
    let win_multi = w
        .picked_entry()
        .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows)
        && w.windows_editions.len() > 1;
    let several = editions.len() > 1 || releases.len() > 1 || win_multi;
    let (chosen, chosen_width, chosen_px): (E<'_>, Length, f32) = if win_multi {
        #[derive(Clone, PartialEq, Eq)]
        struct WinEd {
            index: u32,
            name: String,
        }
        impl std::fmt::Display for WinEd {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.name)
            }
        }
        let items: Vec<WinEd> = w
            .windows_editions
            .iter()
            .map(|e| WinEd {
                index: e.index,
                name: e.name.clone(),
            })
            .collect();
        let current = w
            .windows_edition
            .and_then(|idx| items.iter().find(|i| i.index == idx).cloned())
            .or_else(|| items.first().cloned());
        // Wide enough for the longest name ("Windows 11 Pro N for Workstations"), so the list
        // doesn't cut names off.
        let longest = items
            .iter()
            .map(|i| i.name.chars().count())
            .max()
            .unwrap_or(0);
        let width = (longest as f32 * 7.6 + 48.0).clamp(220.0, 340.0);
        let p: E<'_> =
            crate::picker::picker(items, current, |e| Message::PickWindowsEdition(e.index))
                .width(width)
                .padding([7, 12])
                .text_size(14.0)
                .into();
        (p, Length::Shrink, width)
    } else if several {
        let mut pickers = Row::new().spacing(8);
        let mut px = 0.0;
        if editions.len() > 1 {
            let items = editions
                .iter()
                .map(|e| Flavour {
                    id: e.id.clone(),
                    name: e.edition_name().to_string(),
                })
                .collect();
            pickers = pickers.push(picker(items, 240.0));
            px += 240.0;
        } else if let Some(e) = w.picked_entry() {
            px += text_px(e.edition_name(), 8.5);
            pickers = pickers.push(
                container(text(e.edition_name().to_string()).size(15).font(SEMIBOLD))
                    .padding([6, 0]),
            );
        }
        if releases.len() > 1 {
            let items = releases
                .iter()
                .map(|e| Flavour {
                    id: e.id.clone(),
                    name: e.release.as_ref().map(|r| r.label()).unwrap_or_default(),
                })
                .collect();
            pickers = pickers.push(picker(items, 130.0));
            px += 138.0;
        }
        (pickers.into(), Length::Shrink, px)
    } else {
        (
            text(selected).size(15).font(SEMIBOLD).into(),
            190.into(),
            190.0,
        )
    };
    let selected_col = column![
        text("SELECTED").size(12).font(SEMIBOLD).color(MUTED),
        chosen
    ]
    .spacing(if several { 6 } else { 2 })
    .width(if app.narrow {
        Length::Fill
    } else {
        chosen_width
    });
    let get_iso = if w.can_download() {
        None
    } else {
        w.picked_entry()
            .and_then(|e| e.homepage.as_deref())
            .filter(|u| u.starts_with("https://"))
    };
    // What the row needs without the drop box, to show the box only where it fits on one line.
    let used = chosen_px
        + 41.0
        + text_px("Download for me", 7.2)
        + 48.0
        + text_px(&iso_label, 7.2)
        + 48.0
        + if get_iso.is_some() { 100.0 } else { 0.0 };
    let mut buttons = row![
        source_choice(
            "Download for me".into(),
            w.source == Source::Download,
            w.can_download().then_some(Message::UseDownload)
        ),
        source_choice(
            iso_label,
            matches!(w.source, Source::Iso(_)),
            Some(Message::ChooseIso)
        ),
    ]
    .spacing(if app.narrow { 14 } else { 20 })
    .align_y(Alignment::Center);
    if let Some(url) = get_iso {
        buttons = buttons.push(
            button(text("Get ISO ↗").size(13).font(MEDIUM))
                .padding([8, 4])
                .style(style::link)
                .on_press(Message::OpenUrl(url.to_string())),
        );
    }
    // Narrow: the pickers above the source buttons, no drop box (the heading says an ISO
    // can be dropped anywhere).
    let source_row: E<'_> = if app.narrow {
        column![selected_col, buttons].spacing(12).into()
    } else {
        let mut r = row![
            selected_col,
            container(space())
                .width(1)
                .height(40)
                .style(|_| container::Style {
                    background: Some(BORDER.into()),
                    ..container::Style::default()
                }),
            buttons,
        ]
        .spacing(20)
        .align_y(Alignment::Center);
        // The panel's inner width: window less the screen's and the panel's padding.
        if app.width - 56.0 - 42.0 - used >= 270.0 {
            r = r.push(
                container(
                    text("Or drop an ISO or disk image here")
                        .size(13)
                        .wrapping(text::Wrapping::None),
                )
                .padding([10, 14])
                .width(Length::Fill)
                .style(style::dashed),
            );
        }
        r.into()
    };
    let mut source_col = Column::new().spacing(10);
    if let Some(img) = &w.image {
        // A disk image replaces the system: it is copied as it is.
        source_col = source_col.push(
            row![
                column![
                    text("COPYING A DISK IMAGE").size(12).font(SEMIBOLD).color(MUTED),
                    text(img.name()).size(15).font(SEMIBOLD),
                    text(format!(
                        "{} · {} disk · every drive gets an exact copy, with its accounts and settings",
                        img.format.replace("vpc", "vhd").to_ascii_uppercase(),
                        hitch_core::drive::human_bytes(img.size_bytes)
                    ))
                    .size(12)
                    .color(MUTED),
                ]
                .spacing(2)
                .width(Length::Fill),
                button(text("Choose another…").size(13).font(MEDIUM))
                    .padding([9, 14])
                    .style(style::secondary)
                    .on_press(Message::ChooseImage),
                button(text("Pick a system instead").size(13).font(MEDIUM))
                    .padding([9, 14])
                    .style(style::secondary)
                    .on_press(Message::ClearImage),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        );
    } else {
        source_col = source_col.push(source_row);
    }
    if let Some(e) = &app.image_error {
        source_col = source_col.push(text(e).size(12).color(style::DANGER));
    }
    let source = container(source_col)
        .padding([16, 20])
        .width(Length::Fill)
        .style(style::panel);

    column![
        main_area(column![top, scroll(grid).height(Length::Fill), source].spacing(18)),
        footer(
            column![
                hint(
                    app,
                    "Packages come straight from each distro's official servers."
                ),
                offline_line(app)
            ]
            .spacing(4)
            .into(),
            vec![
                secondary("Copy a disk image…", Message::ChooseImage),
                primary("Next: choose drives", next_msg(app))
            ]
        )
    ]
    .into()
}

/// Windows builds run in a small Linux VM: whether its parts are kept for building offline.
fn offline_line(app: &App) -> E<'_> {
    use crate::Offline;
    if !cfg!(windows) && !app.demo {
        return space().height(0).into();
    }
    let link = |label: &'static str| {
        button(text(label).size(12).font(MEDIUM))
            .padding([0, 0])
            .style(style::link)
            .on_press(Message::PrepareOffline)
    };
    match &app.offline {
        Offline::Ready => text("Ready for offline builds: the builder VM's parts are kept.")
            .size(12)
            .color(MUTED)
            .into(),
        Offline::Preparing => {
            text("Getting ready for offline builds… (about 100 MB, a few minutes)")
                .size(12)
                .color(MUTED)
                .into()
        }
        Offline::NotReady => row![
            text("Building with no internet?").size(12).color(MUTED),
            link("Get ready for offline use")
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into(),
        Offline::Failed(e) => row![
            text(format!("Not ready for offline builds: {e}"))
                .size(12)
                .color(style::DANGER),
            link("Try again")
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into(),
    }
}

/// Arrange Linux distro cards into 4 balanced family columns for wide screens:
/// - Col 0: Ubuntu (row 1), Linux Mint, Pop!_OS
/// - Col 1: Fedora Workstation (row 1), Bazzite, openSUSE Tumbleweed
/// - Col 2: Debian (row 1), Kali Linux, Zorin OS
/// - Col 3: Arch Linux (row 1), CachyOS, NixOS
fn linux_columns<'a>(
    entries: &[&'a hitch_core::CatalogEntry],
) -> [Vec<&'a hitch_core::CatalogEntry>; 4] {
    use hitch_core::catalog::Family;
    let mut cols: [Vec<&'a hitch_core::CatalogEntry>; 4] = Default::default();
    let mut tail = Vec::new();
    for &e in entries {
        if e.edition_id() == "zorin-core" {
            tail.push((2, e));
            continue;
        }
        // Keep the Linux Mint card in the Ubuntu column even when LMDE (debian-live) is picked.
        if e.group.as_deref() == Some("linuxmint") {
            cols[0].push(e);
            continue;
        }
        match e.family {
            Family::Casper => {
                if e.group.as_deref() == Some("ubuntu") || e.edition_id() == "ubuntu-desktop" {
                    cols[0].insert(0, e);
                } else {
                    cols[0].push(e);
                }
            }
            Family::FedoraLive | Family::Atomic => {
                if e.group.as_deref() == Some("fedora") || e.edition_id() == "fedora-workstation" {
                    cols[1].insert(0, e);
                } else {
                    cols[1].push(e);
                }
            }
            Family::DebianLive => {
                if e.group.as_deref() == Some("debian") || e.edition_id() == "debian" {
                    cols[2].insert(0, e);
                } else {
                    cols[2].push(e);
                }
            }
            Family::Arch => {
                if e.edition_id() == "arch-linux" {
                    cols[3].insert(0, e);
                } else {
                    cols[3].push(e);
                }
            }
            Family::OpenSuse => tail.push((1, e)),
            Family::NixOs => tail.push((3, e)),
            Family::Windows => tail.push((usize::MAX, e)),
        }
    }
    for (col_idx, e) in tail {
        let idx = if col_idx < cols.len() {
            col_idx
        } else {
            cols.iter()
                .enumerate()
                .min_by_key(|(_, c)| c.len())
                .map(|(i, _)| i)
                .unwrap_or(0)
        };
        cols[idx].push(e);
    }
    cols
}

/// The chip on a card that stands for several editions: Ubuntu's flavours, Mint's desktops,
/// Pop!_OS for each kind of graphics.
fn group_chip(e: &hitch_core::CatalogEntry, members: usize) -> String {
    match e.group.as_deref() {
        Some("ubuntu") => format!("{} flavours", members - 1),
        _ => format!("{members} editions"),
    }
}

/// One entry of the flavour picker.
#[derive(Debug, Clone, PartialEq)]
struct Flavour {
    id: String,
    name: String,
}

impl std::fmt::Display for Flavour {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// A small label on a card, kept on one line.
fn chip<'a>(label: impl text::IntoFragment<'a>) -> E<'a> {
    container(
        text(label)
            .size(11)
            .font(MEDIUM)
            .wrapping(text::Wrapping::None),
    )
    .padding([3, 7])
    .style(style::chip)
    .into()
}

fn card<'a>(app: &'a App, e: &'a hitch_core::CatalogEntry) -> E<'a> {
    let selected = app.wizard.picked.as_deref() == Some(e.id.as_str());
    let (bg, sel) = style::card_colours(&e.id);
    // 0 → 1 as the card turns into the picked one (colour fades across, tick pops in).
    let b = app.motion.card(&e.id, selected);
    let fg = mix(INK, WHITE, b);
    // A release shows its version under the distro's name ("Kubuntu" / "26.04 LTS").
    let (name, version) = match &e.release {
        Some(r) => (split_name(e.edition_name()).0, r.label()),
        None => split_name(&e.name),
    };
    let sb = match e.secure_boot {
        SecureBoot::Works => "Secure Boot ✓",
        SecureBoot::NeedsKeyEnrollment => "MOK key / SB off",
        SecureBoot::MustBeOff => "Secure Boot off",
    };
    let mut chips = Row::new().spacing(6).push(chip(sb));
    // (Experimental already says it.)
    if !e.tested && e.support != hitch_core::Support::Experimental {
        chips = chips.push(chip("Untested"));
    }
    let flavours = app.wizard.editions_in_group(e).len();
    if flavours > 1 && app.wizard.search.trim().is_empty() {
        chips = chips.push(chip(group_chip(e, flavours)));
    }
    if e.support == hitch_core::Support::Experimental {
        chips = chips.push(chip("Experimental"));
    }
    let tick: E<'a> = if b > 0.02 {
        let size = (22.0 * b.clamp(0.0, 1.2)).max(1.0);
        container(
            text("✓")
                .size(12.0 * b.clamp(0.3, 1.2))
                .font(SEMIBOLD)
                .color(alpha(sel, b)),
        )
        .center(size)
        .style(move |_| container::Style {
            background: Some(alpha(WHITE, b).into()),
            border: iced::Border {
                radius: 11.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        })
        .into()
    } else {
        space().into()
    };
    button(
        column![
            row![
                column![
                    text(name).size(18).font(SEMIBOLD).color(fg),
                    text(version).size(13).font(MEDIUM).color(fg),
                ]
                .spacing(3),
                space::horizontal(),
                tick
            ],
            space::vertical(),
            chips.wrap().vertical_spacing(6)
        ]
        .spacing(8),
    )
    .padding(20)
    .width(Length::Fill)
    .height(156)
    .style(style::card(bg, sel, b))
    .on_press(Message::Pick(e.id.clone()))
    .into()
}

/// "Ubuntu 26.04 LTS" -> ("Ubuntu", "26.04 LTS"); "Linux Mint (Cinnamon)" -> ("Linux Mint", "Cinnamon").
fn split_name(name: &str) -> (String, String) {
    if let Some((a, b)) = name.split_once(" (") {
        return (a.to_string(), b.trim_end_matches(')').to_string());
    }
    match name.find(|c: char| c.is_ascii_digit()) {
        Some(i) if i > 0 => (name[..i].trim().to_string(), name[i..].to_string()),
        _ => match name.rsplit_once(' ') {
            Some((a, b)) if ["Core", "Workstation", "Lite", "Tumbleweed"].contains(&b) => {
                (a.to_string(), b.to_string())
            }
            _ => (name.to_string(), "Latest release".to_string()),
        },
    }
}

// --- 2. Drives ---------------------------------------------------------------------------

fn drives(app: &App) -> E<'_> {
    let w = &app.wizard;
    let usb = w.usb_drives();
    let internal = w.internal_drives();
    let top = row![
        column![
            text(context_line(app)).size(13).font(MEDIUM).color(TEAL),
            title(
                "Where should it go?",
                "Pick one drive, or several to write them all at once. The list updates as you plug drives in."
            )
        ]
        .spacing(6)
        .width(Length::Fill),
        button(
            text("Select all USB drives")
                .size(13)
                .font(MEDIUM)
                .wrapping(text::Wrapping::None)
        )
            .padding([9, 14])
            .style(style::secondary)
            .on_press(Message::SelectAllUsb)
    ]
    .spacing(16)
    .align_y(Alignment::End);

    let mut list = Column::new().spacing(8);
    list = list.push(
        row![
            text("USB drives").size(12).font(SEMIBOLD).color(MUTED),
            space::horizontal(),
            text(format!("{} selected", w.selected.len()))
                .size(12)
                .color(MUTED),
        ]
        .padding([0, 2]),
    );
    if usb.is_empty() {
        list = list.push(
            container(text("Plug in a USB drive. It shows up here on its own.").size(13))
                .padding(18)
                .width(Length::Fill)
                .style(style::dashed),
        );
    }
    for d in usb {
        list = list.push(rise(app.motion.drive_in(&d.id.0), drive_row(app, d)));
    }
    if !internal.is_empty() {
        list = list.push(space().height(8)).push(
            row![
                text(format!("Internal drives ({})", internal.len()))
                    .size(12)
                    .font(SEMIBOLD)
                    .color(MUTED),
                space::horizontal(),
                text("Installs here erase the whole disk")
                    .size(12)
                    .color(style::DANGER),
            ]
            .padding([0, 2]),
        );
        for d in internal {
            list = list.push(rise(app.motion.drive_in(&d.id.0), drive_row(app, d)));
        }
    }
    // Windows To Go is built straight onto its drive, so there is no image to save.
    let windows = w
        .picked_entry()
        .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows);
    if !windows {
        let vdisks = w.virtual_disks();
        list = list.push(space().height(8)).push(
            row![
                text("Virtual disks").size(12).font(SEMIBOLD).color(MUTED),
                space::horizontal(),
                button(text("Save as a virtual disk…").size(12).font(MEDIUM))
                    .padding([5, 10])
                    .style(style::secondary)
                    .on_press(Message::AddVirtualDisk),
            ]
            .align_y(Alignment::Center)
            .padding([0, 2]),
        );
        if vdisks.is_empty() {
            list = list.push(
                container(
                    text("A .vmdk (VMware, VirtualBox, QEMU), .vhdx (Hyper-V), .vdi or .qcow2 file. No drive needed.")
                        .size(13),
                )
                .padding(14)
                .width(Length::Fill)
                .style(style::dashed),
            );
        }
        for d in vdisks {
            list = list.push(rise(app.motion.drive_in(&d.id.0), drive_row(app, d)));
        }
    }
    let mut body = column![top].spacing(18);
    if let Some(e) = &app.drives_error {
        body = body.push(
            container(text(format!("Couldn't list drives: {e}")).size(13))
                .padding([10, 14])
                .width(Length::Fill)
                .style(style::tinted(style::DANGER_TINT)),
        );
    }
    body = body.push(scroll(list).height(Length::Fill));
    if w.offer_keep_existing() {
        let keep = w.keep_existing;
        body = body.push(section(
            "What's on the drive",
            row![
                option_box(
                    "Erase it",
                    "The whole drive becomes this system.",
                    !keep,
                    Message::KeepExisting(false)
                ),
                option_box(
                    "Keep it",
                    "Adds this system in its free space, with a start menu to pick from.",
                    keep,
                    Message::KeepExisting(true)
                ),
            ]
            .spacing(10),
        ));
        if let (Some(r), Some(e)) = (w.keep_room(), w.picked_entry())
            && r.max >= r.min
        {
            body = body.push(keep_bar(r, &e.name, &e.id));
        }
    }
    column![
        main_area(body),
        footer(
            hint(app, ""),
            vec![
                secondary("Back", Message::Back),
                primary("Next: options", next_msg(app))
            ]
        )
    ]
    .into()
}

/// "Keep it": the drive's partition that can be made smaller (Windows' NTFS, or on Linux an ext4
/// or btrfs one) and its free space as a bar, the new system at
/// its right end, with a handle to drag for its size (like a partition editor, in GB).
fn keep_bar<'a>(r: crate::model::KeepRoom, name: &str, id: &str) -> E<'a> {
    use hitch_core::drive::human_bytes;
    const GB: f64 = 1e9;
    let total = r.ntfs + r.free;
    let taken = r.taken_from_ntfs();
    let windows_after = r.ntfs - taken;
    let free_after = r.free.saturating_sub(r.size);
    let (pastel, strong) = style::card_colours(id);
    // Each stretch's share of the bar, in thousandths (at least one, so it stays visible).
    let part = |bytes: u64, bg, border, label: String| -> Option<E<'a>> {
        (bytes > 0).then(|| {
            let portion = ((bytes as u128 * 1000 / total.max(1) as u128) as u16).max(1);
            container(text(label).size(11).font(MEDIUM).color(INK))
                .padding([0, 6])
                .center_y(Length::Fill)
                .clip(true)
                .width(Length::FillPortion(portion))
                .height(Length::Fill)
                .style(style::bar_part(bg, border))
                .into()
        })
    };
    let owner = r.part_name();
    let mut bar = Row::new().spacing(2).height(36);
    match r.ntfs_used {
        Some(used) if r.ntfs > 0 => {
            bar = bar.extend(part(used, style::DASHED, style::DASHED, owner.clone()));
            bar = bar.extend(part(
                windows_after.saturating_sub(used),
                style::TRACK,
                BORDER,
                "unused".into(),
            ));
        }
        _ => {
            bar = bar.extend(part(windows_after, style::TRACK, BORDER, owner.clone()));
        }
    }
    bar = bar.extend(part(free_after, WHITE, BORDER, "free".into()));
    bar = bar.extend(part(r.size, pastel, strong, name.to_string()));
    // The handle, over the bar: where the new system starts, in GB from the bar's left end.
    let total_gb = total as f64 / GB;
    let at = (total - r.size) as f64 / GB;
    let handle = iced::widget::slider(0.0..=total_gb, at, Message::KeepSize)
        .step(1.0)
        .height(36)
        .style(style::bar_handle);
    let bar = iced::widget::stack![container(bar).padding([0, 4]), handle];

    let mut lines = vec![format!("{name} gets {}.", human_bytes(r.size))];
    if r.ntfs > 0 {
        lines.push(if taken > 0 {
            format!(
                "{owner} partition: {} → {}.",
                human_bytes(r.ntfs),
                human_bytes(windows_after)
            )
        } else {
            format!("{owner} partition stays {}.", human_bytes(r.ntfs))
        });
    }
    if free_after > 0 {
        lines.push(format!("{} stays free.", human_bytes(free_after)));
    }
    let mut info = column![text(lines.join(" ")).size(13).color(INK)].spacing(4);
    let limit = match r.ntfs_used {
        _ if r.ntfs == 0 => format!(
            "Drag the handle: from {} up to the drive's free space.",
            human_bytes(r.min)
        ),
        Some(used) => format!(
            "Drag the handle: from {} to about {}. The {owner} partition holds {} and keeps that plus 15% (at least 4 GB); Hitch checks the exact amount before changing anything.",
            human_bytes(r.min),
            human_bytes(r.max),
            human_bytes(used)
        ),
        None => format!(
            "Drag the handle: from {} to about {}. What the {owner} partition holds can't be read before writing; Hitch checks it first and stops, changing nothing, if it's too much.",
            human_bytes(r.min),
            human_bytes(r.max)
        ),
    };
    info = info.push(text(limit).size(12).color(MUTED));
    section("Space for the new system", column![bar, info].spacing(8))
}

/// A target as people read it: a virtual disk's path without the `vdisk:` tag.
fn shown_target(t: &str) -> &str {
    t.strip_prefix(hitch_core::drive::VIRTUAL_PREFIX)
        .unwrap_or(t)
}

fn drive_detail(d: &Drive) -> String {
    let bus = match d.bus {
        hitch_core::Bus::Usb => "USB",
        hitch_core::Bus::Sata => "SATA",
        hitch_core::Bus::Nvme => "NVMe",
        hitch_core::Bus::Other => "Drive",
        hitch_core::Bus::File => {
            let path = d.id.0.trim_start_matches(hitch_core::drive::VIRTUAL_PREFIX);
            let kind = path.rsplit_once('.').map(|(_, e)| e.to_ascii_uppercase());
            return format!(
                "{} virtual disk · {}",
                kind.unwrap_or_else(|| "VHDX".into()),
                path
            );
        }
    };
    let mut parts = vec![bus.to_string(), d.id.0.clone()];
    if !d.mountpoints.is_empty() {
        parts.push("in use — will be unmounted".into());
    }
    parts.join(" · ")
}

fn drive_row<'a>(app: &'a App, d: &'a Drive) -> E<'a> {
    let blocked = drive_blocker(d);
    let on = app.wizard.is_selected(&d.id);
    // 0 → 1 (with a little overshoot) as the drive is ticked.
    let m = app.motion.mark(&d.id.0, on);
    let mut detail = drive_detail(d);
    if let Some(b) = blocked {
        detail = format!("{detail} · {b}");
    }
    let mut notes = Row::new().spacing(6);
    for w in &d.warnings {
        notes = notes.push(
            container(text(w).size(11).font(MEDIUM))
                .padding([3, 7])
                .style(style::tinted(style::WARN_TINT)),
        );
    }
    let mf = m.clamp(0.0, 1.0);
    let mark = container(
        text(if m > 0.05 { "✓" } else { "" })
            .size((12.0 * m.clamp(0.2, 1.25)).max(1.0))
            .font(SEMIBOLD)
            .color(alpha(WHITE, mf)),
    )
    .center(20)
    .style(move |_| container::Style {
        background: (mf > 0.0).then_some(alpha(TEAL, mf).into()),
        border: iced::Border {
            color: mix(style::DASHED, TEAL, mf),
            width: 1.5,
            radius: 5.0.into(),
        },
        ..container::Style::default()
    });
    button(
        row![
            mark,
            column![
                text(d.model.trim()).size(15).font(SEMIBOLD),
                text(detail).size(12).color(MUTED),
            ]
            .spacing(2),
            space::horizontal(),
            notes,
            text(d.size_human()).size(15).font(SEMIBOLD),
        ]
        .spacing(14)
        .align_y(Alignment::Center),
    )
    .padding([12, 16])
    .width(Length::Fill)
    .style(style::drive_row(mf))
    .on_press_maybe(
        blocked
            .is_none()
            .then(|| Message::ToggleDrive(d.id.clone())),
    )
    .into()
}

// --- 3. Options --------------------------------------------------------------------------

fn section<'a>(label: &'a str, content: impl Into<E<'a>>) -> E<'a> {
    column![
        text(label).size(12).font(SEMIBOLD).color(MUTED),
        content.into()
    ]
    .spacing(8)
    .into()
}

fn option_box<'a>(head: &'a str, sub: &'a str, on: bool, msg: Message) -> E<'a> {
    button(
        column![
            text(head).size(14).font(SEMIBOLD),
            text(sub).size(12).color(MUTED)
        ]
        .spacing(2),
    )
    .padding([10, 14])
    .width(Length::FillPortion(1))
    .style(style::choice(on))
    .on_press(msg)
    .into()
}

fn options(app: &App) -> E<'_> {
    let w = &app.wizard;
    let mode = row![
        option_box(
            "Portable",
            "Boots on any PC. Best for USB drives.",
            w.mode == InstallMode::Portable,
            Message::Mode(InstallMode::Portable)
        ),
        option_box(
            "This PC only",
            if w.picked_entry()
                .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows)
            {
                "Adds to this PC's boot menu and enables major Windows upgrades."
            } else {
                "Also adds it to this PC's boot menu."
            },
            w.mode == InstallMode::ThisPc,
            Message::Mode(InstallMode::ThisPc)
        ),
    ]
    .spacing(10);

    let mut acct_tabs = Row::new().spacing(0);
    for (a, label) in Accounts::ALL {
        acct_tabs = acct_tabs.push(
            button(
                text(label)
                    .size(13)
                    .font(if w.accounts == a { SEMIBOLD } else { MEDIUM }),
            )
            .padding([7, 14])
            .style(style::segment(w.accounts == a))
            .on_press(Message::Accounts(a)),
        );
    }
    let acct_tabs = container(acct_tabs).padding(3).style(style::segment_track);
    let flags = row![
        checkbox(w.force_change)
            .label("Ask for a new password at first login")
            .on_toggle(Message::ForceChange)
            .size(16)
            .text_size(13)
            .style(style::check),
        checkbox(w.admin)
            .label("Make this account an administrator")
            .on_toggle(Message::Admin)
            .size(16)
            .text_size(13)
            .style(style::check),
    ]
    .spacing(24);
    let field = |placeholder: &'static str, value: &str, secure: bool, f: fn(String) -> Message| {
        text_input(placeholder, value)
            .on_input(f)
            .secure(secure)
            .size(13)
            .padding([9, 12])
            .style(style::input)
    };
    let account_body: E<'_> = match w.accounts {
        Accounts::AskOnFirstBoot => text(if w.system_asks_for_account() {
            "Each drive's user picks their own name, password, language and keyboard the \
             first time it starts, using the system's own setup screens."
        } else {
            "Each drive's user picks their own name and password the first time it starts, \
             on a short Hitch screen before the login screen."
        })
        .size(13)
        .color(MUTED)
        .into(),
        Accounts::SameForAll => column![
            row![
                field("Username", &w.username, false, Message::Username).width(220),
                field("Password", &w.password, true, Message::Password).width(220),
            ]
            .spacing(10),
            flags
        ]
        .spacing(10)
        .into(),
        Accounts::PerDrive => {
            let mut rows = Column::new().spacing(6);
            for (i, (d, r)) in w.selected_drives().into_iter().zip(&w.rows).enumerate() {
                rows = rows.push(
                    row![
                        text(format!("{} {}", d.model.trim(), d.size_human()))
                            .size(13)
                            .width(220),
                        text_input("Username", &r.username)
                            .on_input(move |s| Message::RowUsername(i, s))
                            .size(13)
                            .padding([7, 10])
                            .width(180)
                            .style(style::input),
                        text_input("Password", &r.password)
                            .on_input(move |s| Message::RowPassword(i, s))
                            .secure(!w.show_passwords)
                            .size(13)
                            .padding([7, 10])
                            .width(180)
                            .style(style::input),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
            }
            let small = |label: &'static str, msg: Message| {
                button(text(label).size(13).font(MEDIUM))
                    .padding([7, 12])
                    .style(style::secondary)
                    .on_press(msg)
            };
            let mut tools = row![
                small("Import CSV…", Message::ImportCsv),
                small("Generate passwords", Message::GeneratePasswords),
                small("Save list…", Message::SaveAccounts),
                checkbox(w.show_passwords)
                    .label("Show passwords")
                    .on_toggle(Message::ShowPasswords)
                    .size(16)
                    .text_size(13)
                    .style(style::check),
            ]
            .spacing(10)
            .align_y(Alignment::Center);
            if let Some(n) = &app.notice {
                tools = tools.push(text(n).size(12).color(MUTED));
            }
            column![tools, rows, flags].spacing(10).into()
        }
    };
    let names = match (w.hostname_for(1), w.selected.len()) {
        (None, _) => "Empty: each system's usual name".to_string(),
        (Some(a), 1) => format!("Becomes {a}"),
        (Some(_), n) => format!(
            "Becomes {}",
            (1..=n.min(3))
                .filter_map(|i| w.hostname_for(i))
                .collect::<Vec<_>>()
                .join(", ")
                + if n > 3 { ", …" } else { "" }
        ),
    };
    let time_zone = row![
        crate::picker::picker(
            hitch_core::tz::all().iter().copied(),
            Some(w.timezone),
            Message::Timezone
        )
        .text_size(13.0)
        .padding([8, 12])
        .width(220)
        .menu_height(320.0),
        text("Time zone. The clock is set to it on first start.")
            .size(12)
            .color(MUTED)
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let language = row![
        crate::picker::picker(
            hitch_core::lang::LANGUAGES.iter().copied(),
            Some(w.language),
            Message::Language
        )
        .text_size(13.0)
        .padding([8, 12])
        .width(220)
        .menu_height(320.0),
        crate::picker::picker(
            hitch_core::lang::KEYBOARDS.iter().copied(),
            Some(w.keyboard()),
            Message::Keyboard
        )
        .text_size(13.0)
        .padding([8, 12])
        .width(220)
        .menu_height(320.0),
        text(if w.keyboard().layouts.contains(',') {
            "Alt+Shift switches between the layouts."
        } else {
            "The keyboard follows the language unless you pick another."
        })
        .size(12)
        .color(MUTED)
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let advanced = row![
        column![
            text("Computer names").size(13).font(SEMIBOLD),
            row![
                text_input("lab", &w.hostname_base)
                    .on_input(Message::HostnameBase)
                    .size(13)
                    .padding([8, 12])
                    .width(160)
                    .style(style::input),
                text(names).size(12).color(MUTED)
            ]
            .spacing(10)
            .align_y(Alignment::Center)
        ]
        .spacing(6),
        space::horizontal(),
        {
            let mut work_col = Column::new().spacing(6);
            if w.can_direct_to_drive() {
                work_col = work_col.push(
                    checkbox(w.direct_to_drive)
                        .label("Direct to drive")
                        .on_toggle(Message::DirectToDrive)
                        .size(16)
                        .text_size(13)
                        .style(style::check),
                );
            }
            work_col
                .push(
                    row![
                        text("Work folder").size(13).font(SEMIBOLD),
                        button(text("Change…").size(12).font(MEDIUM))
                            .padding([2, 8])
                            .style(style::link)
                            .on_press(Message::ChooseWork),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .push(text(app.work.display().to_string()).size(12).color(MUTED))
                .push(
                    text(if w.direct_to_drive() {
                        match (w.work_free, w.work_needed()) {
                            (Some(f), Some(n)) => format!(
                                "Direct to drive · {} free · needs about {} for ISO",
                                hitch_core::drive::human_bytes(f),
                                hitch_core::drive::human_bytes(n)
                            ),
                            (None, Some(n)) => format!(
                                "Direct to drive · needs about {} for ISO",
                                hitch_core::drive::human_bytes(n)
                            ),
                            _ => "Direct to drive · no temporary space needed".into(),
                        }
                    } else {
                        match (w.work_free, w.work_needed()) {
                            (Some(f), Some(n)) => format!(
                                "{} free · needs about {}",
                                hitch_core::drive::human_bytes(f),
                                hitch_core::drive::human_bytes(n)
                            ),
                            (Some(f), None) => {
                                format!("{} free", hitch_core::drive::human_bytes(f))
                            }
                            _ => String::new(),
                        }
                    })
                    .size(12)
                    .color(MUTED),
                )
        }
    ];

    let account_section = column![acct_tabs].spacing(10);
    let account_section = account_section.push(account_body);
    let body = column![
        column![
            text(context_line(app)).size(13).font(MEDIUM).color(TEAL),
            title(
                "A few choices",
                "The defaults work for most people. You can just press Next."
            )
        ]
        .spacing(6),
        section("INSTALL MODE", mode),
        section(
            "LANGUAGE AND TIME",
            column![language, time_zone].spacing(10)
        ),
        section("USER ACCOUNT", account_section),
        section(
            "ADVANCED",
            container(advanced).padding([12, 16]).style(style::panel)
        ),
    ]
    .spacing(18);
    column![
        main_area(scroll(body).height(Length::Fill)),
        footer(
            hint(app, ""),
            vec![
                secondary("Back", Message::Back),
                primary("Next: review", next_msg(app))
            ]
        )
    ]
    .into()
}

// --- 4. Review ---------------------------------------------------------------------------

fn review(app: &App) -> E<'_> {
    let w = &app.wizard;
    let n = w.selected.len();
    let name = w.subject();
    let drives_word = if n == 1 { "drive" } else { "drives" };
    let account = match w.accounts {
        Accounts::AskOnFirstBoot => "account chosen on first start".to_string(),
        Accounts::SameForAll => format!("same account “{}” for all", w.username),
        Accounts::PerDrive => "one account per drive".to_string(),
    };
    let mode = match w.mode {
        InstallMode::Portable => "Portable",
        InstallMode::ThisPc => "This PC only",
    };
    let source = match &w.source {
        Source::Download => "downloaded from the official servers".to_string(),
        Source::Iso(Some(p)) => format!(
            "built from {}",
            p.file_name().unwrap_or_default().to_string_lossy()
        ),
        Source::Iso(None) => String::new(),
    };
    // The keyboard only when it isn't the language's own.
    let keyboard = match w.keyboard {
        Some(k) if Some(k) != hitch_core::lang::keyboard(w.language.keyboard) => {
            format!(" · {k}")
        }
        _ => String::new(),
    };
    let summary = match &w.image {
        Some(img) => format!(
            "An exact copy of {} ({}) on every drive: its own accounts, settings and IDs",
            img.name(),
            hitch_core::drive::human_bytes(img.size_bytes)
        ),
        None => format!(
            "{mode} · {}{keyboard} · {} · {account} · {source}",
            w.language.name,
            w.timezone.replace('_', " ")
        ),
    };

    let headers = row![
        text("Drive")
            .size(12)
            .font(SEMIBOLD)
            .color(MUTED)
            .width(Length::FillPortion(3)),
        text("Size")
            .size(12)
            .font(SEMIBOLD)
            .color(MUTED)
            .width(Length::FillPortion(1)),
        text("Computer name")
            .size(12)
            .font(SEMIBOLD)
            .color(MUTED)
            .width(Length::FillPortion(2)),
        text("Account")
            .size(12)
            .font(SEMIBOLD)
            .color(MUTED)
            .width(Length::FillPortion(2)),
    ];
    let mut table = Column::new()
        .spacing(0)
        .push(container(headers).padding([10, 16]));
    for (i, d) in w.selected_drives().into_iter().enumerate() {
        let acct = match w.accounts {
            // An exact copy keeps the image's own.
            _ if w.image.is_some() => "as in the image".to_string(),
            Accounts::AskOnFirstBoot => "—".to_string(),
            Accounts::SameForAll => w.username.clone(),
            Accounts::PerDrive => w
                .rows
                .get(i)
                .map(|r| r.username.clone())
                .unwrap_or_default(),
        };
        table = table.push(
            container(
                row![
                    column![
                        text(d.model.trim()).size(14).font(SEMIBOLD),
                        text(shown_target(&d.id.0)).size(12).color(MUTED)
                    ]
                    .width(Length::FillPortion(3)),
                    text(d.size_human()).size(13).width(Length::FillPortion(1)),
                    text(if w.image.is_some() {
                        "as in the image".to_string()
                    } else {
                        w.hostname_for(i + 1).unwrap_or_else(|| "—".into())
                    })
                    .size(13)
                    .width(Length::FillPortion(2)),
                    text(acct).size(13).width(Length::FillPortion(2)),
                ]
                .align_y(Alignment::Center),
            )
            .padding([10, 16])
            .style(|_| container::Style {
                border: iced::Border {
                    color: BORDER,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            }),
        );
    }
    let mut notes = Column::new().spacing(6);
    if w.accounts != Accounts::AskOnFirstBoot && w.force_change {
        notes = notes.push(
            text("The new user will be asked to choose their own password the first time they log in.")
                .size(13)
                .color(MUTED),
        );
    }
    if let Some(e) = w.picked_entry()
        && e.secure_boot != SecureBoot::Works
    {
        notes = notes.push(text(e.secure_boot.badge()).size(13).color(MUTED));
    }
    let missing = w.missing_tools();
    if !missing.is_empty() {
        let mut panel = Column::new().spacing(8).push(
            text("This PC needs a few more tools for this build")
                .size(14)
                .font(SEMIBOLD)
                .color(style::DANGER),
        );
        for t in &missing {
            panel = panel.push(text(format!("{} — for {}", t.command, t.purpose)).size(13));
        }
        let mut actions = Row::new().spacing(10).align_y(Alignment::Center);
        match w.install_command() {
            Some(cmd) => {
                panel = panel.push(text("Install them in a terminal:").size(13).color(MUTED));
                actions = actions
                    .push(
                        container(text(cmd.clone()).size(13).font(iced::Font::MONOSPACE))
                            .padding([8, 12])
                            .style(style::dashed),
                    )
                    .push(
                        button(text("Copy").size(13).font(MEDIUM))
                            .padding([8, 14])
                            .style(style::secondary)
                            .on_press(Message::CopyText(cmd)),
                    );
            }
            None => {
                panel = panel.push(
                    text("Install them with your distro's package manager.")
                        .size(13)
                        .color(MUTED),
                );
            }
        }
        actions = actions.push(
            button(text("Check again").size(13).font(MEDIUM))
                .padding([8, 14])
                .style(style::secondary)
                .on_press(Message::RecheckTools),
        );
        notes = notes.push(
            container(panel.push(actions))
                .padding([12, 16])
                .style(style::panel),
        );
    }
    // "Keep it": the sizes chosen on the drive bar, and what shrinking Windows needs.
    if let (Some(r), Some(e)) = (w.keep_room(), w.picked_entry()) {
        use hitch_core::drive::human_bytes;
        let mut lines = column![
            text(format!("{} gets {}.", e.name, human_bytes(r.size)))
                .size(13)
                .font(MEDIUM)
        ]
        .spacing(4);
        if r.taken_from_ntfs() > 0 && r.linux_fs.is_some() {
            lines = lines.push(
                text(format!(
                    "The {} partition is made smaller: {} → {}. Shut down the Linux on it if it is running somewhere; Hitch checks its file system first and stops, changing nothing, if it has errors or holds too much to give that.",
                    r.part_name(),
                    human_bytes(r.ntfs),
                    human_bytes(r.ntfs - r.taken_from_ntfs())
                ))
                .size(13)
                .color(style::DANGER),
            );
        } else if r.taken_from_ntfs() > 0 {
            lines = lines.push(
                text(format!(
                    "Windows' partition is made smaller: {} → {}. Shut that Windows down fully first (not sleep or hibernate, and with Fast Startup off); Hitch stops, changing nothing, if Windows wasn't shut down or holds too much to give that.",
                    human_bytes(r.ntfs),
                    human_bytes(r.ntfs - r.taken_from_ntfs())
                ))
                .size(13)
                .color(style::DANGER),
            );
        }
        notes = notes.push(container(lines).padding([10, 14]).style(style::panel));
    }
    if let Some(target) = w.internal_confirm_target() {
        notes = notes.push(
            container(
                row![
                    text(format!("Internal drive — type \"{target}\" to confirm:"))
                        .size(13)
                        .font(MEDIUM)
                        .color(style::DANGER),
                    text_input(&target, &w.internal_confirm)
                        .on_input(Message::InternalConfirm)
                        .padding([7, 12])
                        .width(220)
                        .style(style::input),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([10, 14])
            .style(style::panel),
        );
    }
    if let Some(e) = &app.drives_error {
        notes = notes.push(text(e).size(13).color(style::DANGER));
    }

    let confirm = checkbox(w.backed_up)
        .label("I've backed up anything I need from them")
        .on_toggle(Message::BackedUp)
        .size(16)
        .text_size(13)
        .style(style::check);
    let keep = w.keeps_existing();
    let erase = button(
        text(if keep {
            "Install next to it"
        } else {
            "Erase and install"
        })
        .size(14)
        .font(SEMIBOLD),
    )
    .padding([11, 22])
    .on_press_maybe(w.review_ready().then_some(Message::Start));
    // Nothing is erased when the system goes next to what is on the drive.
    let erase = if keep {
        erase.style(style::primary)
    } else {
        erase.style(style::danger_waking(app.motion.erase.value(app.motion.now)))
    };

    let body = column![
        column![
            text(context_line(app)).size(13).font(MEDIUM).color(TEAL),
            title(
                if w.image.is_some() {
                    format!("Copy {name} to {n} {drives_word}")
                } else if keep {
                    format!("Add {name} to this drive")
                } else {
                    format!("Install {name} on {n} {drives_word}")
                },
                summary
            )
        ]
        .spacing(6),
        container(scroll(table)).style(style::panel).max_height(300),
        notes,
    ]
    .spacing(18);
    let warning = if keep && w.keep_shrinks() {
        let owner = w.keep_room().map_or("Windows".into(), |r| r.part_name());
        text(format!(
            "What's on the drive stays; the {owner} partition is made smaller."
        ))
        .size(13)
        .font(MEDIUM)
        .color(style::DANGER)
    } else if keep {
        text(format!(
            "What's on the drive stays; {name} goes into its free space."
        ))
        .size(13)
        .font(MEDIUM)
        .color(TEAL)
    } else {
        text(format!(
            "Everything on these {n} {drives_word} will be erased."
        ))
        .size(13)
        .font(MEDIUM)
        .color(style::DANGER)
    };
    // Narrow: the warning and the backup box go on a line of their own above the buttons.
    if app.narrow {
        return column![
            main_area(body),
            column![warning, confirm]
                .spacing(10)
                .padding(Padding::from([0, 28]).top(12)),
            footer(secondary("Back", Message::Back), vec![erase.into()])
        ]
        .into();
    }
    column![
        main_area(body),
        footer(
            row![secondary("Back", Message::Back), warning]
                .spacing(14)
                .align_y(Alignment::Center)
                .into(),
            vec![confirm.into(), erase.into()]
        )
    ]
    .into()
}

// --- 5. Progress -------------------------------------------------------------------------

fn bar<'a>(value: f32, colour: iced::Color, girth: f32) -> E<'a> {
    progress_bar(0.0..=1.0, value)
        .girth(girth)
        .style(move |_| progress_bar::Style {
            background: style::TRACK.into(),
            bar: colour.into(),
            border: iced::Border {
                radius: (girth / 2.0).into(),
                ..iced::Border::default()
            },
        })
        .into()
}

fn progress(app: &App) -> E<'_> {
    let Some(p) = &app.progress else {
        return text("").into();
    };
    let m = &app.motion;
    // The bars glide towards the real progress instead of jumping.
    let overall = m.progress.value.clamp(0.0, p.fraction());
    let pct = (overall * 100.0).round() as u32;
    let failed = p.error.is_some();
    let running = !failed && !p.finished;
    // A slow breath on the bar while work goes on, so a long step never looks frozen.
    let breath = if running {
        let ph = crate::anim::phase(p.started, m.now, std::time::Duration::from_millis(1800));
        (1.0 - (ph * std::f32::consts::TAU).cos()) / 2.0
    } else {
        0.0
    };
    let mut drives = Column::new().spacing(8);
    for d in &p.drives {
        let colour = match d.state {
            DriveState::Failed => style::DANGER,
            DriveState::Done => TEAL,
            _ => style::TEAL_DARK,
        };
        drives = drives.push(
            container(
                column![
                    row![
                        column![
                            text(&d.model).size(14).font(SEMIBOLD),
                            text(format!(
                                "{}{}",
                                d.hostname
                                    .as_ref()
                                    .map(|h| format!("{h} · "))
                                    .unwrap_or_default(),
                                d.size
                            ))
                            .size(12)
                            .color(MUTED)
                        ]
                        .spacing(2),
                        space::horizontal(),
                        text(d.speed_label()).size(12).color(MUTED),
                        text(d.state_label()).size(13).font(MEDIUM),
                    ]
                    .spacing(14)
                    .align_y(Alignment::Center),
                    bar(m.drive_bar(&d.target, d.fraction()), colour, 6.0)
                ]
                .spacing(10),
            )
            .padding([12, 16])
            .style(style::panel),
        );
    }
    let mut body = column![
        column![
            text(format!(
                "{} · started {}",
                context_line(app),
                started_words(p.started.elapsed().as_secs())
            ))
            .size(13)
            .font(MEDIUM)
            .color(TEAL),
            row![
                title(p.headline(), p.detail()),
                space::horizontal(),
                text(format!("{pct}%")).size(26).font(SEMIBOLD)
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(6),
        bar(
            overall,
            if failed {
                style::DANGER
            } else {
                mix(TEAL, WHITE, 0.28 * breath)
            },
            10.0
        ),
    ]
    .spacing(16);
    if !p.building() || failed {
        body = body.push(scroll(drives).height(Length::Fill));
    } else if !p.downloading() {
        body = body.push(
            text(if p.steps == 0 {
                p.step_label.clone()
            } else {
                format!("Step {} of {}: {}", p.step, p.steps, p.step_label)
            })
            .size(13)
            .color(MUTED),
        );
    }
    if let Some(slow) = p.slow_drive() {
        body = body.push(
            container(
                text(format!(
                    "The {} drive is slow. It will work, but it may feel sluggish when booted.",
                    slow.model
                ))
                .size(13),
            )
            .padding([10, 14])
            .width(Length::Fill)
            .style(style::tinted(style::WARN_TINT)),
        );
    }
    if app.show_log {
        let mut log = Column::new().spacing(2);
        for l in &p.log {
            log = log.push(text(l).size(12).font(iced::Font::MONOSPACE).color(MUTED));
        }
        body = body.push(
            container(scroll(log).anchor_bottom().height(110))
                .padding(12)
                .width(Length::Fill)
                .style(style::panel),
        );
    }
    let details = button(
        text(if app.show_log {
            "Hide details"
        } else {
            "Show details"
        })
        .size(13)
        .font(MEDIUM),
    )
    .style(style::link)
    .on_press(Message::ToggleLog);
    // The whole log, to paste into a bug report: what ran, on which version.
    let copy_log = button(text("Copy log").size(13).font(MEDIUM))
        .style(style::link)
        .on_press(Message::CopyText(format!(
            "Hitch {} on {}\n{}\n",
            crate::update::current_version(),
            std::env::consts::OS,
            p.log.join("\n")
        )));
    let details = row![details, copy_log].spacing(4);
    let end: E<'_> = if failed && p.ended.is_some() {
        secondary("Back to review", Message::Cancel)
    } else {
        secondary("Cancel", Message::Cancel)
    };
    column![main_area(body), footer(details.into(), vec![end])].into()
}

// --- 6. Done -----------------------------------------------------------------------------

fn done(app: &App) -> E<'_> {
    let Some(p) = &app.progress else {
        return text("").into();
    };
    let w = &app.wizard;
    let n = p.drives.len();
    let name = w.subject();
    let took_s = p.took().as_secs();
    let mut list = Column::new().spacing(8);
    for (i, d) in p.drives.iter().enumerate() {
        // Each drive's tick pops in after the one before it.
        let pop = app.motion.done_pop(i);
        let tick = container(
            text(if pop > 0.05 { "✓" } else { "" })
                .size((12.0 * pop.clamp(0.2, 1.3)).max(1.0))
                .font(SEMIBOLD)
                .color(WHITE),
        )
        .center(22)
        .style(move |_| container::Style {
            background: Some(alpha(TEAL, pop.clamp(0.0, 1.0)).into()),
            border: iced::Border {
                radius: 11.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        });
        list = list.push(rise(
            app.motion.stagger(i),
            container(
                row![
                    tick,
                    column![
                        text(&d.model).size(14).font(SEMIBOLD),
                        text(format!("{} · {}", shown_target(&d.target), d.size))
                            .size(12)
                            .color(MUTED)
                    ]
                    .spacing(2),
                    space::horizontal(),
                    text(d.hostname.clone().unwrap_or_default())
                        .size(13)
                        .font(MEDIUM),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([10, 16])
            .style(style::panel),
        ));
    }
    let account_line = match w.accounts {
        Accounts::AskOnFirstBoot => {
            "Each drive asks for its user's name and password the first time it starts.".to_string()
        }
        Accounts::SameForAll => format!(
            "Account “{}” on every drive.{}",
            w.username,
            if w.force_change {
                " A new password is set at first login."
            } else {
                ""
            }
        ),
        Accounts::PerDrive => "Each drive has its own account.".to_string(),
    };
    let image = p
        .image_bytes
        .map(hitch_core::drive::human_bytes)
        .unwrap_or_default();
    let keep = checkbox(app.keep_image)
        .label(format!(
            "Keep the built image for next time ({image} in {})",
            app.work.display()
        ))
        .on_toggle(Message::KeepImage)
        .size(16)
        .text_size(13)
        .style(style::check);

    let howto = column![
        text("Starting a PC from a drive").size(14).font(SEMIBOLD),
        text("1  Plug the drive in and turn the PC on.").size(13),
        text("2  Tap the boot menu key straight away.").size(13),
        text("3  Pick the drive from the list.").size(13),
        space().height(6),
        boot_keys(),
        text(
            "Not listed? Look for “Boot menu” on the screen as the PC starts, or check its manual."
        )
        .size(12)
        .color(MUTED),
    ]
    .spacing(6);

    let mut left = column![
        column![
            text("Finished").size(13).font(MEDIUM).color(TEAL),
            title(
                format!(
                    "{n} {} ready",
                    if n == 1 { "drive is" } else { "drives are" }
                ),
                format!(
                    "{name}, {}. {}. Took {}.",
                    match w.mode {
                        InstallMode::Portable => "portable",
                        InstallMode::ThisPc => "for this PC",
                    },
                    if w.direct_to_drive() {
                        "Installed directly to the drive"
                    } else {
                        "Each one was checked after writing"
                    },
                    took_words(took_s)
                )
            )
        ]
        .spacing(6),
        scroll(list).height(Length::Fill),
        text(account_line).size(13).color(MUTED),
    ]
    .spacing(16)
    .width(Length::FillPortion(3));
    // Windows finishes setting itself up on the first start (drivers, then setup), restarting
    // between steps; people mistake that for a drive that doesn't boot.
    if w.picked_entry()
        .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows)
    {
        left = left.push(
            container(
                text(
                    "The first start takes a while: Windows sets itself up and restarts on its \
                     own a few times. Leave the drive in until it reaches setup or the desktop.",
                )
                .size(13)
                .color(INK),
            )
            .padding([10, 14])
            .width(Length::Fill)
            .style(style::panel),
        );
    }
    if !w.direct_to_drive() {
        left = left.push(keep);
    }
    let right = container(howto)
        .padding(18)
        .width(Length::FillPortion(2))
        .style(style::panel);
    column![
        main_area(row![left, right].spacing(24)),
        footer(
            text("You can unplug the drives now.")
                .size(12)
                .color(MUTED)
                .into(),
            vec![primary("Make more drives", Some(Message::MakeMore))]
        )
    ]
    .into()
}

fn boot_keys<'a>() -> E<'a> {
    let keys = [
        ("Dell", "F12"),
        ("HP", "F9 or Esc"),
        ("Lenovo", "F12 or Novo"),
        ("Acer", "F12"),
        ("ASUS", "F8 or Esc"),
        ("MSI", "F11"),
        ("Apple Intel", "hold Option"),
    ];
    let mut c = Column::new().spacing(3);
    for (brand, key) in keys {
        c = c.push(
            row![
                text(brand).size(12).color(MUTED).width(100),
                text(key).size(12).font(MEDIUM)
            ]
            .spacing(8),
        );
    }
    c.into()
}

#[cfg(test)]
mod tests {
    use super::{linux_columns, split_name};
    use crate::model::Wizard;
    use hitch_core::Catalog;

    #[test]
    fn card_names_split_into_name_and_version() {
        let s = |n: &str| split_name(n);
        assert_eq!(s("Ubuntu 26.04 LTS"), ("Ubuntu".into(), "26.04 LTS".into()));
        assert_eq!(
            s("Linux Mint (Cinnamon)"),
            ("Linux Mint".into(), "Cinnamon".into())
        );
        assert_eq!(s("Zorin OS Core"), ("Zorin OS".into(), "Core".into()));
        assert_eq!(s("CachyOS"), ("CachyOS".into(), "Latest release".into()));
    }

    #[test]
    fn linux_columns_places_families_under_primary_row() {
        let catalog = Catalog::from_toml(include_str!("../../../catalog/catalog.toml")).unwrap();
        let w = Wizard::new(catalog);
        let entries = w.entries();
        let cols = linux_columns(&entries);
        fn ids<'a>(col: &[&'a hitch_core::CatalogEntry]) -> Vec<&'a str> {
            col.iter().map(|e| e.edition_id()).collect()
        }
        assert_eq!(
            ids(&cols[0]),
            vec!["ubuntu-desktop", "linuxmint-cinnamon", "popos"]
        );
        assert_eq!(
            ids(&cols[1]),
            vec!["fedora-workstation", "bazzite", "opensuse-tumbleweed-kde"]
        );
        assert_eq!(
            ids(&cols[2]),
            vec!["debian-gnome", "kali-linux", "zorin-core"]
        );
        assert_eq!(ids(&cols[3]), vec!["arch-linux", "cachyos", "nixos"]);
    }

    #[test]
    fn linux_columns_keeps_picked_ubuntu_flavour_in_row_one_col_one() {
        let catalog = Catalog::from_toml(include_str!("../../../catalog/catalog.toml")).unwrap();
        let mut w = Wizard::new(catalog);
        w.pick("kubuntu-desktop@26.04");
        let entries = w.entries();
        let cols = linux_columns(&entries);
        assert_eq!(cols[0][0].edition_id(), "kubuntu-desktop");
        assert_eq!(cols[1][0].edition_id(), "fedora-workstation");
        assert_eq!(cols[2][0].edition_id(), "debian-gnome");
        assert_eq!(cols[3][0].edition_id(), "arch-linux");

        // Picking LMDE (debian-live) keeps the Mint card in the Ubuntu column,
        // and picking another Debian desktop keeps Debian in row 1 col 3.
        w.pick("linuxmint-lmde");
        let cols = linux_columns(&w.entries());
        assert_eq!(cols[0][1].edition_id(), "linuxmint-lmde");
        w.pick("debian-kde");
        let cols = linux_columns(&w.entries());
        assert_eq!(cols[2][0].edition_id(), "debian-kde");
    }
}

/// "under a minute", "1 minute", "12 minutes".
fn took_words(secs: u64) -> String {
    match secs.div_ceil(60) {
        0 | 1 if secs < 60 => "under a minute".into(),
        1 => "1 minute".into(),
        m => format!("{m} minutes"),
    }
}

/// "just now", "3 min ago".
fn started_words(secs: u64) -> String {
    match secs / 60 {
        0 => "just now".into(),
        m => format!("{m} min ago"),
    }
}

#[cfg(test)]
#[test]
fn elapsed_times_read_naturally() {
    assert_eq!(took_words(0), "under a minute");
    assert_eq!(took_words(59), "under a minute");
    assert_eq!(took_words(60), "1 minute");
    assert_eq!(took_words(61), "2 minutes");
    assert_eq!(started_words(30), "just now");
    assert_eq!(started_words(185), "3 min ago");
}
