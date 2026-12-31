//! The part of a command's dialog about when it starts by itself.

use std::cell::{Cell, RefCell};

use covo_core::cron::Cron;
use covo_core::schedule::{DAYS, EVERY_DAY, Schedule, clock, interval, moment, now, parse_clock};

use super::*;

const INTERVALS: [u32; 8] = [5, 15, 30, 60, 120, 240, 360, 720];
const NEVER: u32 = 0;
const EVERY: u32 = 1;
const AT: u32 = 2;
const CUSTOM: u32 = 3;
const EXAMPLES: [&str; 6] = [
    "*/15 9-18 * * mon-fri",
    "0 9,18 * * *",
    "0 */2 * * *",
    "0 3 * * sun",
    "0 9 1 * *",
    "0 9 1 */3 *",
];
const UPDATE: &str = "To use it, finish the update: Menu > Stop everything and quit";

pub(super) struct Automatic {
    kind: adw::ComboRow,
    every: adw::ComboRow,
    intervals: Vec<u32>,
    time: adw::EntryRow,
    week: adw::PreferencesRow,
    days: Vec<gtk::ToggleButton>,
    cron: adw::EntryRow,
    /// What the expression means, or what is wrong with it.
    meaning: gtk::Label,
    meaning_row: adw::PreferencesRow,
    /// The expression that came from another choice, until the user changes it.
    converted: RefCell<String>,
    before: Cell<u32>,
    /// Neither kept alive nor with a daemon that does not know schedules.
    available: Cell<bool>,
    supported: bool,
    supports_cron: bool,
}

impl Automatic {
    pub(super) fn new(schedule: Option<Schedule>, revision: u32) -> Self {
        let supported = revision >= 6;
        let kind = adw::ComboRow::builder()
            .title("Run automatically")
            .model(&gtk::StringList::new(&["Never", "At intervals", "At a time", "Custom"]))
            .build();
        if !supported {
            kind.set_subtitle(UPDATE);
        }

        let mut intervals = INTERVALS.to_vec();
        let (mut selected, mut minutes, mut minute, mut days) = (NEVER, 60, 9 * 60, EVERY_DAY);
        let mut expression = String::new();
        match schedule {
            Some(Schedule::Cron { expression: e }) => (selected, expression) = (CUSTOM, e),
            Some(Schedule::Every { minutes: m }) => (selected, minutes) = (EVERY, m),
            Some(Schedule::At { minute: m, days: d }) => (selected, minute, days) = (AT, m, d),
            None => (),
        }
        // Written by hand in the file.
        if !intervals.contains(&minutes) {
            intervals.push(minutes);
            intervals.sort();
        }
        let names: Vec<_> = intervals.iter().map(|m| interval(*m)).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let place = intervals.iter().position(|m| *m == minutes).unwrap_or(0) as u32;
        let every = adw::ComboRow::builder()
            .title("Every")
            .model(&gtk::StringList::new(&names))
            .selected(place)
            .build();

        let time = adw::EntryRow::builder()
            .title("Time (such as 9:30)")
            .text(clock(minute))
            .activates_default(true)
            .build();
        let line = gtk::Box::builder()
            .homogeneous(true)
            .spacing(4)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        let days: Vec<_> = DAYS
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let day = gtk::ToggleButton::builder()
                    .label(*name)
                    .active(days >> i & 1 == 1)
                    .css_classes(["day"])
                    .build();
                line.append(&day);
                day
            })
            .collect();
        let week = adw::PreferencesRow::builder().activatable(false).child(&line).build();

        let cron = adw::EntryRow::builder()
            .title("Cron expression")
            .text(&expression)
            .activates_default(true)
            .build();
        cron.add_css_class("cron");
        cron.add_suffix(&examples(&cron));
        let meaning = gtk::Label::builder()
            .xalign(0.)
            .wrap(true)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(14)
            .margin_end(14)
            .css_classes(["caption"])
            .build();
        let meaning_row =
            adw::PreferencesRow::builder().activatable(false).child(&meaning).build();

        kind.set_selected(selected);
        let this = Self {
            kind,
            every,
            intervals,
            time,
            week,
            days,
            cron,
            meaning,
            meaning_row,
            converted: RefCell::default(),
            before: Cell::new(selected),
            available: Cell::new(true),
            supported,
            supports_cron: revision >= 7,
        };
        this.update();
        this
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &gtk::Widget> {
        [
            self.kind.upcast_ref(),
            self.every.upcast_ref(),
            self.time.upcast_ref(),
            self.week.upcast_ref(),
            self.cron.upcast_ref(),
            self.meaning_row.upcast_ref(),
        ]
        .into_iter()
    }

    pub(super) fn set_available(&self, available: bool) {
        self.available.set(available);
        self.update();
    }

    /// Show only what the choice needs.
    fn update(&self) {
        let usable = self.available.get() && self.supported;
        let kind = self.kind.selected();
        self.kind.set_sensitive(usable);
        self.every.set_visible(usable && kind == EVERY);
        self.time.set_visible(usable && kind == AT);
        self.week.set_visible(usable && kind == AT);
        self.cron.set_visible(usable && kind == CUSTOM);
        self.meaning_row.set_visible(usable && kind == CUSTOM);
        self.explain();
        if parse_clock(&self.time.text()).is_some() {
            self.time.remove_css_class("error");
        } else {
            self.time.add_css_class("error");
        }
    }

    fn explain(&self) {
        let parsed = Cron::parse(&self.cron.text());
        let (text, good) = match &parsed {
            _ if !self.supports_cron => (UPDATE.to_owned(), false),
            Err(error) => (error.clone(), false),
            Ok(cron) => {
                let now = now();
                let mut last = now;
                let times: Vec<_> = (0..3)
                    .map_while(|_| {
                        last = cron.next(last)?;
                        Some(moment(last, now))
                    })
                    .collect();
                let next = format!("Next: {}", times.join(" · "));
                (cron.describe().map_or(next.clone(), |words| format!("{words}\n{next}")), true)
            }
        };
        self.meaning.set_text(&text);
        // While it is being typed it is not wrong yet.
        let wrong = !good && self.supports_cron && !self.cron.text().trim().is_empty();
        for widget in [self.meaning.upcast_ref::<gtk::Widget>(), self.cron.upcast_ref()] {
            if wrong {
                widget.add_css_class("error");
            } else {
                widget.remove_css_class("error");
            }
        }
    }

    /// Going to an expression, start from what was chosen until now.
    fn convert(&self) {
        let before = self.before.replace(self.kind.selected());
        if self.kind.selected() != CUSTOM || before == CUSTOM {
            return;
        }
        let text = self.cron.text();
        if !text.is_empty() && *self.converted.borrow() != text.as_str() {
            return;
        }
        let same = self.chosen(before).and_then(|s| s.to_cron());
        let same = same.unwrap_or_else(|| "0 9 * * mon-fri".into());
        self.converted.replace(same.clone());
        self.cron.set_text(&same);
    }

    pub(super) fn connect_changed(self: &Rc<Self>, changed: impl Fn() + Clone + 'static) {
        let run = {
            let this = Rc::downgrade(self);
            move || {
                if let Some(this) = this.upgrade() {
                    this.convert();
                    this.update();
                }
                changed();
            }
        };
        let each = run.clone();
        self.kind.connect_selected_notify(move |_| each());
        let each = run.clone();
        self.kind.connect_sensitive_notify(move |_| each());
        for day in &self.days {
            let each = run.clone();
            day.connect_toggled(move |_| each());
        }
        let each = run.clone();
        self.cron.connect_changed(move |_| each());
        self.time.connect_changed(move |_| run());
    }

    fn chosen_days(&self) -> u8 {
        self.days.iter().enumerate().map(|(i, day)| u8::from(day.is_active()) << i).sum()
    }

    pub(super) fn is_valid(&self) -> bool {
        !self.available.get()
            || match self.kind.selected() {
                AT => parse_clock(&self.time.text()).is_some() && self.chosen_days() != 0,
                CUSTOM => self.supports_cron && Cron::parse(&self.cron.text()).is_ok(),
                _ => true,
            }
    }

    pub(super) fn schedule(&self) -> Option<Schedule> {
        if !self.available.get() {
            return None;
        }
        self.chosen(self.kind.selected())
    }

    fn chosen(&self, kind: u32) -> Option<Schedule> {
        match kind {
            CUSTOM => {
                let expression = self.cron.text().split_whitespace().collect::<Vec<_>>().join(" ");
                Some(Schedule::Cron { expression })
            }
            EVERY => {
                let minutes = *self.intervals.get(self.every.selected() as usize)?;
                Some(Schedule::Every { minutes })
            }
            AT => {
                let minute = parse_clock(&self.time.text())?;
                Some(Schedule::At { minute, days: self.chosen_days() })
            }
            _ => None,
        }
    }
}

/// A button with ready expressions to start from.
fn examples(entry: &adw::EntryRow) -> gtk::MenuButton {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder().child(&list).css_classes(["menu"]).build();
    for expression in EXAMPLES {
        let words = Cron::parse(expression).ok().and_then(|c| c.describe()).unwrap_or_default();
        let label = |text: &str, classes: &[&str]| {
            gtk::Label::builder().label(text).xalign(0.).css_classes(classes.to_vec()).build()
        };
        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.append(&label(&words, &["example"]));
        text.append(&label(expression, &["caption", "dim-label", "monospace"]));
        let button = gtk::Button::builder().child(&text).css_classes(["flat"]).build();
        button.connect_clicked(glib::clone!(
            #[weak]
            entry,
            #[weak]
            popover,
            move |_| {
                popover.popdown();
                entry.set_text(expression);
            }
        ));
        list.append(&button);
    }
    gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("Examples")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .popover(&popover)
        .build()
}
