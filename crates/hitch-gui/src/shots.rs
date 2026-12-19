//! `HITCH_SHOTS=<folder> hitch-os`: walk through the screens with demo data, save a PNG
//! of each (for checking the layout against the mockups, and for the README), then quit.

use crate::model::{Accounts, RowInput, Screen};
use crate::progress::{Event, Progress};
use crate::{App, Message};
use hitch_core::protocol::{BuildEvent, HelperEvent, Phase};
use iced::{Task, window};
use std::time::Duration;

const NAMES: [&str; 8] = [
    "1-system",
    "2-drives",
    "3-options",
    "4-review",
    "5-progress",
    "6-done",
    // Keeping what is on a drive (one drive with files and free space).
    "7-drives-keep",
    "8-review-keep",
];

pub fn show(app: &mut App, n: usize) -> Task<Message> {
    let w = &mut app.wizard;
    match n {
        0 => {
            w.pick("ubuntu-desktop@26.04");
            w.screen = Screen::System;
        }
        1 => {
            for id in ["/dev/sdb", "/dev/sdc", "/dev/sdd"] {
                w.toggle(&hitch_core::DriveId(id.into()));
            }
            w.screen = Screen::Drives;
        }
        2 => {
            w.accounts = Accounts::PerDrive;
            for (r, u) in w.rows.iter_mut().zip(["amina", "rafi", "nadia"]) {
                *r = RowInput {
                    username: u.into(),
                    password: "x".into(),
                    hostname: None,
                };
            }
            w.hostname_base = "lab".into();
            w.screen = Screen::Options;
        }
        3 => {
            w.backed_up = true;
            w.screen = Screen::Review;
        }
        4 => {
            let hostnames = (1..=w.selected.len()).map(|i| w.hostname_for(i)).collect();
            let mut p = Progress::new(&w.selected_drives(), hostnames);
            p.apply(Event::Build(BuildEvent::Step {
                index: 11,
                total: 11,
                label: "Finishing the image".into(),
            }));
            p.apply(Event::Build(BuildEvent::Done {
                image: "os.img".into(),
                size_bytes: 6_100_000_000,
            }));
            for (t, done, speed) in [
                ("/dev/sdb", 5_000_000_000, 95_000_000),
                ("/dev/sdc", 3_900_000_000, 210_000_000),
                ("/dev/sdd", 900_000_000, 9_000_000),
            ] {
                p.apply(Event::Helper(HelperEvent::Progress {
                    target: t.into(),
                    phase: Phase::Writing,
                    done_bytes: done,
                    total_bytes: 6_100_000_000,
                    bytes_per_sec: speed,
                }));
            }
            app.progress = Some(p);
            app.show_log = true;
            w.screen = Screen::Progress;
        }
        5 => {
            if let Some(p) = &mut app.progress {
                for t in ["/dev/sdb", "/dev/sdc", "/dev/sdd"] {
                    p.apply(Event::Helper(HelperEvent::Finished {
                        target: t.into(),
                        verified: true,
                    }));
                    p.apply(Event::Helper(HelperEvent::Personalized {
                        target: t.into(),
                        disk_guid: String::new(),
                        firstboot_conf: true,
                        fs_uuid: None,
                        fs_uuid_kept: None,
                    }));
                }
                p.apply(Event::Finished);
            }
            w.screen = Screen::Done;
        }
        6 => {
            app.progress = None;
            w.selected.clear();
            w.accounts = Accounts::AskOnFirstBoot;
            w.toggle(&hitch_core::DriveId("/dev/sdc".into()));
            w.keep_existing = true;
            // Dragged past the free space: Windows' partition is made smaller.
            w.keep_size = Some(150_000_000_000);
            w.screen = Screen::Drives;
        }
        7 => {
            w.backed_up = true;
            w.screen = Screen::Review;
        }
        _ => return iced::exit(),
    }
    // Let the window draw (and the drive list arrive) before the picture is taken.
    Task::perform(tokio::time::sleep(Duration::from_millis(700)), |_| ())
        .then(|_| window::latest())
        .then(move |id| match id {
            Some(id) => window::screenshot(id).map(move |s| Message::Shotted(n, s)),
            None => Task::none(),
        })
}

pub fn save(app: &mut App, n: usize, s: window::Screenshot) -> Task<Message> {
    if let Some(dir) = &app.shots {
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join(format!("{}.png", NAMES[n]));
        if let Err(e) = image::save_buffer(
            &path,
            &s.rgba,
            s.size.width,
            s.size.height,
            image::ExtendedColorType::Rgba8,
        ) {
            eprintln!("{}: {e}", path.display());
        }
    }
    Task::done(Message::Shot(n + 1))
}
