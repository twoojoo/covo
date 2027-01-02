//! A text looked for in every terminal: the lines that have it, and how to get to them.

use covo_core::proto::{Found, FoundLine};

use super::*;

/// How long the terminal may take to show its contents, and to be given its size.
const ARRIVAL: Duration = Duration::from_millis(1500);
/// Before that the list has the focus, and then the terminal.
const SETTLED: Duration = Duration::from_millis(60);

pub(super) struct Everywhere {
    dialog: adw::Dialog,
    entry: gtk::SearchEntry,
    list: gtk::ListBox,
    pages: gtk::Stack,
    empty: adw::StatusPage,
    /// Changes with each search, so that late answers are recognized.
    turn: Cell<u64>,
    /// What the list shows, in the same order.
    lines: RefCell<Vec<Line>>,
}

struct Line {
    tab: u64,
    /// How many newer lines of its terminal have the text.
    nth: usize,
    found: FoundLine,
    /// Title of its terminal, and how many lines it has.
    title: String,
    count: usize,
}

/// A line to go to, in a terminal that may not be there yet.
pub(super) struct Target {
    tab: u64,
    query: String,
    nth: usize,
    line: String,
    since: Instant,
    landed: bool,
}

impl Everywhere {
    fn new(covo: &Rc<Covo>, query: &str) -> Rc<Self> {
        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Find in all terminals")
            .search_delay(150)
            .hexpand(true)
            .text(query)
            .build();
        let list = gtk::ListBox::new();
        list.add_css_class("navigation-sidebar");
        list.set_selection_mode(gtk::SelectionMode::Browse);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        let empty = adw::StatusPage::builder().css_classes(["compact"]).build();
        let pages = gtk::Stack::new();
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&scroller, Some("list"));
        let header = adw::HeaderBar::builder().title_widget(&entry).build();
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        content.set_content(Some(&pages));
        let dialog = adw::Dialog::builder()
            .title("Find in all terminals")
            .content_width(720)
            .content_height(520)
            .child(&content)
            .build();
        let this = Rc::new(Self {
            dialog,
            entry,
            list,
            pages,
            empty,
            turn: Cell::default(),
            lines: RefCell::default(),
        });

        let weak = Rc::downgrade(&this);
        this.list.set_header_func(move |row, before| {
            let Some(this) = weak.upgrade() else { return };
            let lines = this.lines.borrow();
            let Some(line) = lines.get(row.index() as usize) else { return };
            let before = before.and_then(|b| lines.get(b.index() as usize));
            let first = before.is_none_or(|b| b.tab != line.tab);
            row.set_header(first.then(|| heading(line)).as_ref());
        });
        let (weak, window) = (Rc::downgrade(&this), Rc::downgrade(covo));
        this.entry.connect_search_changed(move |_| {
            if let (Some(this), Some(covo)) = (weak.upgrade(), window.upgrade()) {
                this.search(&covo);
            }
        });
        let (weak, window) = (Rc::downgrade(&this), Rc::downgrade(covo));
        this.list.connect_row_activated(move |_, row| {
            let (Some(this), Some(covo)) = (weak.upgrade(), window.upgrade()) else { return };
            let target = this.lines.borrow().get(row.index() as usize).map(|line| Target {
                tab: line.tab,
                query: this.entry.text().into(),
                nth: line.nth,
                line: line.found.text.clone(),
                since: Instant::now(),
                landed: false,
            });
            this.dialog.close();
            if let Some(target) = target {
                covo.go_to_line(target);
            }
        });
        let closing = this.dialog.downgrade();
        this.entry.connect_stop_search(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
        });
        switcher::arrows(&this.entry, &this.list, &scroller);
        this
    }

    fn search(&self, covo: &Covo) {
        let query = self.entry.text();
        self.turn.set(self.turn.get() + 1);
        if query.is_empty() {
            self.fill(Vec::new());
        } else {
            covo.request(Request::Search { turn: self.turn.get(), query: query.into() });
        }
    }

    fn fill(&self, lines: Vec<Line>) {
        // Empty while the rows of the old ones go away, as they ask for their headers.
        self.lines.take();
        self.list.remove_all();
        let none = lines.is_empty();
        let rows: Vec<_> = lines.iter().map(|line| row(&line.found)).collect();
        self.lines.replace(lines);
        rows.iter().for_each(|row| self.list.append(row));
        self.list.select_row(self.list.row_at_index(0).as_ref());
        let (title, description) = match self.entry.text().is_empty() {
            true => ("Find in all terminals", "In every project, also those out of sight"),
            false => ("Nothing found", "What ran in closed terminals is in the history: Ctrl+Shift+H"),
        };
        self.empty.set_title(title);
        self.empty.set_description(Some(description));
        self.pages.set_visible_child_name(if none { "empty" } else { "list" });
    }
}

fn heading(line: &Line) -> gtk::Box {
    let label = |text: &str, classes: &[&str]| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(classes.to_vec())
            .build()
    };
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.add_css_class("found-heading");
    let title = label(&line.title, &["heading"]);
    title.set_hexpand(true);
    content.append(&title);
    let count = match line.count {
        1 => "1 line".to_owned(),
        count => format!("{count} lines"),
    };
    content.append(&label(&count, &["caption", "dim-label"]));
    content
}

fn row(found: &FoundLine) -> gtk::ListBoxRow {
    let label = gtk::Label::builder()
        .label(markup(found))
        .use_markup(true)
        .xalign(0.)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(["monospace", "found-line"])
        .build();
    gtk::ListBoxRow::builder().child(&label).build()
}

fn markup(found: &FoundLine) -> String {
    let FoundLine { text, from, to } = found;
    let parts = (text.get(..*from), text.get(*from..*to), text.get(*to..));
    let (Some(before), Some(matched), Some(after)) = parts else {
        return glib::markup_escape_text(text).into();
    };
    let [before, matched, after] = [before, matched, after].map(glib::markup_escape_text);
    format!("{before}<span background=\"#f9f06b\" foreground=\"#000000\">{matched}</span>{after}")
}

impl Covo {
    /// Look in every terminal for what is in the field of this one, if anything.
    pub(super) fn find_everywhere(self: &Rc<Self>) {
        if self.revision.get() < 13 {
            return self.toast("To use it, finish the update: Menu > Stop everything and quit");
        }
        if self.window.visible_dialog().is_some() {
            return;
        }
        let query = self.find_entry.text();
        self.find_bar.set_search_mode(false);
        let everywhere = Everywhere::new(self, &query);
        everywhere.fill(Vec::new());
        everywhere.search(self);
        let covo = Rc::downgrade(self);
        everywhere.dialog.connect_closed(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.everywhere.replace(None);
                if covo.target.borrow().as_ref().is_some_and(|t| t.landed) {
                    // Closing gives the focus back to who had it: the field wants it now.
                    let entry = covo.find_entry.clone();
                    glib::idle_add_local_once(move || {
                        entry.grab_focus();
                        entry.set_position(-1);
                    });
                } else {
                    covo.focus_terminal();
                }
            }
        });
        everywhere.dialog.present(Some(&self.window));
        everywhere.dialog.set_focus(Some(&everywhere.entry));
        everywhere.entry.select_region(0, -1);
        self.everywhere.replace(Some(everywhere));
    }

    pub(super) fn found_everywhere(&self, turn: u64, found: Vec<Found>) {
        let everywhere = self.everywhere.borrow().clone();
        let Some(everywhere) = everywhere.filter(|e| e.turn.get() == turn) else { return };
        let state = self.state.borrow();
        let mut found: Vec<_> = found
            .into_iter()
            .filter_map(|f| Some((state.tabs.iter().find(|t| t.id == f.id)?, f)))
            .collect();
        // Those of the project in view first.
        found.sort_by_key(|(tab, _)| tab.project != self.project.get());
        let lines = found.into_iter().flat_map(|(tab, found)| {
            let title = in_project(&state, tab.project, tab.name.clone());
            let count = found.count;
            found.lines.into_iter().enumerate().map(move |(nth, found)| Line {
                tab: tab.id,
                nth,
                found,
                title: title.clone(),
                count,
            })
        });
        everywhere.fill(lines.collect());
    }

    fn go_to_line(self: &Rc<Self>, target: Target) {
        let id = target.tab;
        let Some(tab) = self.tab(id) else { return self.toast("That terminal has just closed") };
        let (hidden, saved) = (tab.info().hidden, tab.info().saved);
        self.target.replace(Some(target));
        match saved.filter(|_| hidden) {
            // Out of sight: the daemon brings it back.
            Some(command) => self.request(Request::Launch { command }),
            None => self.show_tab(id),
        }
        for (after, last) in [(SETTLED, false), (ARRIVAL, true)] {
            let covo = Rc::downgrade(self);
            glib::timeout_add_local_once(after, move || {
                if let Some(covo) = covo.upgrade() {
                    covo.aim(last);
                }
            });
        }
    }

    /// Go to the chosen line, if its terminal shows it by now. Its contents may come, or wrap
    /// differently, after it is in view: until then, do it again.
    pub(super) fn aim(&self, last: bool) {
        let Some(mut target) = self.target.take() else { return };
        let old = target.since.elapsed() >= ARRIVAL;
        let front = self.selected().filter(|t| t.id == target.tab);
        if target.since.elapsed() >= SETTLED
            && let Some(tab) = front
        {
            // The user is already doing something else.
            if target.landed && (self.finding.get() != Some(tab.id) || self.find_entry.text() != target.query) {
                return;
            }
            let lost = !target.landed || !tab.view.has_selection();
            if lost && tab.view.find_line(&target.query, target.nth, &target.line) {
                if !target.landed {
                    self.find_in(tab.id, &target.query);
                }
                target.landed = true;
            } else if old && !target.landed {
                // Gone meanwhile, as programs that redraw do: the newest will do.
                self.find_in(tab.id, &target.query);
                self.find(None);
            }
        }
        if !old && !last {
            self.target.replace(Some(target));
        }
    }

    /// Open the field with a text to look for, ready to go to the next ones.
    fn find_in(&self, id: u64, query: &str) {
        self.finding.set(Some(id));
        self.find_bar.set_search_mode(true);
        self.find_entry.set_text(query);
        self.find_entry.grab_focus();
        self.find_entry.set_position(-1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_the_text() {
        let found = |text: &str, from, to| markup(&FoundLine { text: text.into(), from, to });
        let marked = |text| format!("<span background=\"#f9f06b\" foreground=\"#000000\">{text}</span>");
        assert_eq!(found("a<b> & c", 1, 4), format!("a{} &amp; c", marked("&lt;b&gt;")));
        assert_eq!(found("è", 0, 2), marked("è"));
        // Not at the edge of a character.
        assert_eq!(found("è<", 1, 2), "è&lt;");
    }
}
