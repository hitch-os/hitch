//! Everything that moves on screen, and what sets it moving. `App::update` takes a
//! [`Snapshot`] before handling a message and calls [`Motion::sync`] after, so animations
//! start from what changed (screen, picked system, drives, selection) without every message
//! handler having to know about them.

use crate::anim::{self, Ease, Follow, Tween};
use crate::model::{Screen, Tab, Wizard};
use crate::progress::Progress;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Delay between items of a list that animates in, one after another.
pub const STAGGER: Duration = Duration::from_millis(45);

pub struct Motion {
    /// The frame time the view draws at.
    pub now: Instant,
    /// 0 → 1 as a screen comes in.
    pub screen: Tween,
    /// +1 when moving forward through the steps, -1 when going back (slide direction).
    pub direction: f32,
    /// When the current list (cards, drives) started appearing, for staggering.
    pub list_start: Instant,
    /// Per catalog id: 0 = plain card, 1 = selected.
    pub cards: HashMap<String, Tween>,
    /// Per drive: 0 → 1 as it appears (plugged in, or the list first shown).
    pub drives_in: HashMap<String, Tween>,
    /// Per drive: 0 = unticked, 1 = ticked (pops with a little overshoot).
    pub marks: HashMap<String, Tween>,
    /// The "Erase and install" button waking up once the backup box is ticked.
    pub erase: Tween,
    /// The overall bar and each drive's bar glide towards the real progress.
    pub progress: Follow,
    pub drive_bars: HashMap<String, Follow>,
    /// When the Done screen appeared (its ticks pop in one by one).
    pub done_at: Instant,
}

/// What `sync` compares against.
pub struct Snapshot {
    screen: Screen,
    picked: Option<String>,
    tab: Tab,
    search: String,
    selected: HashSet<String>,
    drives: HashSet<String>,
    backed_up: bool,
}

impl Snapshot {
    pub fn of(w: &Wizard) -> Self {
        Snapshot {
            screen: w.screen,
            picked: w.picked.clone(),
            tab: w.tab,
            search: w.search.clone(),
            selected: w.selected.iter().map(|d| d.0.clone()).collect(),
            drives: w.drives.iter().map(|d| d.id.0.clone()).collect(),
            backed_up: w.backed_up,
        }
    }
}

fn order(s: Screen) -> u8 {
    match s {
        Screen::System => 0,
        Screen::Drives => 1,
        Screen::Options => 2,
        Screen::Review => 3,
        Screen::Progress => 4,
        Screen::Done => 5,
    }
}

impl Motion {
    pub fn new() -> Self {
        let now = Instant::now();
        Motion {
            now,
            screen: Tween::new(0.0, 1.0, now, anim::SLOW, Ease::OutCubic),
            direction: 1.0,
            list_start: now,
            cards: HashMap::new(),
            drives_in: HashMap::new(),
            marks: HashMap::new(),
            erase: Tween::at(0.0),
            progress: Follow::default(),
            drive_bars: HashMap::new(),
            done_at: now,
        }
    }

    pub fn sync(&mut self, before: &Snapshot, w: &Wizard) {
        let now = Instant::now();
        self.now = now;

        if before.screen != w.screen {
            self.direction = if order(w.screen) >= order(before.screen) {
                1.0
            } else {
                -1.0
            };
            self.screen = Tween::new(0.0, 1.0, now, anim::SLOW, Ease::OutCubic);
            self.list_start = now;
            if w.screen == Screen::Drives {
                // Every drive row comes in again, one after another.
                self.drives_in.clear();
                for (i, d) in w.drives.iter().enumerate() {
                    let start = now + STAGGER * i as u32;
                    self.drives_in.insert(
                        d.id.0.clone(),
                        Tween::new(0.0, 1.0, start, anim::MEDIUM, Ease::OutCubic),
                    );
                }
            }
            if w.screen == Screen::Done {
                self.done_at = now;
            }
            if w.screen == Screen::Progress {
                self.progress = Follow::default();
                self.drive_bars.clear();
            }
        }
        if before.tab != w.tab || before.search != w.search {
            self.list_start = now; // the cards that match come in again
        }

        if before.picked != w.picked {
            for (id, to) in [(before.picked.as_ref(), 0.0), (w.picked.as_ref(), 1.0)] {
                if let Some(id) = id {
                    self.cards
                        .entry(id.clone())
                        .or_insert_with(|| Tween::at(1.0 - to))
                        .go(to, now, anim::MEDIUM, Ease::OutCubic);
                }
            }
        }

        // Drives plugged in while the list is showing slide in on their own.
        for d in &w.drives {
            if !before.drives.contains(&d.id.0) && !self.drives_in.contains_key(&d.id.0) {
                self.drives_in.insert(
                    d.id.0.clone(),
                    Tween::new(0.0, 1.0, now, anim::MEDIUM, Ease::OutCubic),
                );
            }
        }

        let now_selected: HashSet<String> = w.selected.iter().map(|d| d.0.clone()).collect();
        for id in now_selected.symmetric_difference(&before.selected) {
            let on = now_selected.contains(id);
            let (to, ease) = if on {
                (1.0, Ease::OutBack)
            } else {
                (0.0, Ease::OutCubic)
            };
            self.marks
                .entry(id.clone())
                .or_insert_with(|| Tween::at(1.0 - to))
                .go(to, now, anim::MEDIUM, ease);
        }

        if before.backed_up != w.backed_up {
            self.erase.go(
                if w.backed_up { 1.0 } else { 0.0 },
                now,
                anim::MEDIUM,
                Ease::OutCubic,
            );
        }
    }

    /// Advance the frame clock; returns whether anything still moves.
    pub fn frame(&mut self, now: Instant, w: &Wizard, progress: Option<&Progress>) -> bool {
        self.now = now;
        let mut moving = false;
        if let Some(p) = progress {
            moving |= self.progress.step(p.fraction(), now);
            for d in &p.drives {
                moving |= self
                    .drive_bars
                    .entry(d.target.clone())
                    .or_default()
                    .step(d.fraction(), now);
            }
        }
        moving || self.busy(w, progress)
    }

    /// Whether the app needs frames: a tween is running, or a screen with ongoing motion
    /// (the progress shimmer) is showing.
    pub fn busy(&self, w: &Wizard, progress: Option<&Progress>) -> bool {
        let now = self.now;
        let tweens = self.screen.active(now)
            || self.erase.active(now)
            || self.cards.values().any(|t| t.active(now))
            || self.drives_in.values().any(|t| t.active(now))
            || self.marks.values().any(|t| t.active(now));
        let lists = now.saturating_duration_since(self.list_start) < Duration::from_millis(900);
        let running = w.screen == Screen::Progress
            && progress.is_some_and(|p| p.error.is_none() && !p.finished);
        let done = w.screen == Screen::Done
            && now.saturating_duration_since(self.done_at) < Duration::from_millis(2000);
        tweens || lists || running || done
    }

    /// The selection blend for a card: 0 plain, 1 selected.
    pub fn card(&self, id: &str, selected: bool) -> f32 {
        self.cards
            .get(id)
            .map(|t| t.value(self.now))
            .unwrap_or(if selected { 1.0 } else { 0.0 })
    }

    pub fn drive_in(&self, id: &str) -> f32 {
        self.drives_in.get(id).map_or(1.0, |t| t.value(self.now))
    }

    pub fn mark(&self, id: &str, selected: bool) -> f32 {
        self.marks
            .get(id)
            .map(|t| t.value(self.now))
            .unwrap_or(if selected { 1.0 } else { 0.0 })
    }

    /// 0 → 1 for the i-th item of the current list, one after another.
    pub fn stagger(&self, i: usize) -> f32 {
        stagger_at(self.list_start, self.now, i)
    }

    /// 0 → 1 (with overshoot) for the i-th tick on the Done screen.
    pub fn done_pop(&self, i: usize) -> f32 {
        let start =
            self.done_at + Duration::from_millis(250) + Duration::from_millis(140) * i as u32;
        Tween::new(0.0, 1.0, start, anim::SLOW, Ease::OutBack).value(self.now)
    }

    pub fn drive_bar(&self, target: &str, fallback: f32) -> f32 {
        self.drive_bars.get(target).map_or(fallback, |f| f.value)
    }
}

pub fn stagger_at(start: Instant, now: Instant, i: usize) -> f32 {
    Tween::new(
        0.0,
        1.0,
        start + STAGGER * i as u32,
        anim::MEDIUM,
        Ease::OutCubic,
    )
    .value(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{catalog, drive};
    use hitch_core::{Bus, DriveId};

    #[test]
    fn changes_set_the_right_things_moving() {
        let mut w = Wizard::new(catalog());
        let mut m = Motion::new();

        let before = Snapshot::of(&w);
        w.pick("ubuntu-desktop@26.04");
        m.sync(&before, &w);
        assert!(m.cards["ubuntu-desktop@26.04"].active(m.now));
        assert_eq!(m.cards["ubuntu-desktop@26.04"].target(), 1.0);

        let before = Snapshot::of(&w);
        w.set_drives(vec![drive("/dev/sdb", 64, Bus::Usb, false)]);
        w.toggle(&DriveId("/dev/sdb".into()));
        w.screen = Screen::Drives;
        m.sync(&before, &w);
        assert!(m.screen.active(m.now));
        assert_eq!(m.direction, 1.0);
        assert!(m.drives_in.contains_key("/dev/sdb"));
        assert_eq!(m.marks["/dev/sdb"].target(), 1.0);

        let before = Snapshot::of(&w);
        w.screen = Screen::System;
        m.sync(&before, &w);
        assert_eq!(m.direction, -1.0, "going back slides the other way");
        assert!(m.busy(&w, None));
    }

    #[test]
    fn staggered_items_start_one_after_another() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_millis(60);
        assert!(stagger_at(t0, later, 0) > stagger_at(t0, later, 1));
        assert_eq!(stagger_at(t0, t0 + Duration::from_secs(2), 5), 1.0);
    }
}
