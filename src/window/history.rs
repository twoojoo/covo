//! What was run, with its output: a list to search and the chosen one next to it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use covo_core::daemon::duration;
use covo_core::diary::{self, Entry};

use super::*;

/// Matches marked in an output.
const MOST_MATCHES: usize = 1000;

pub(super) struct History {
    dialog: adw::Dialog,
    split: adw::NavigationSplitView,
    entry: gtk::SearchEntry,
    scope: gtk::DropDown,
    /// Only the runs of this saved command.
    saved: Option<u64>,
    project: Option<u64>,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    pages: gtk::Stack,
    empty: adw::StatusPage,
    detail: Detail,
    /// Changes with each search, so that late answers are recognized.
    turn: Arc<AtomicU64>,
    /// What the detail shows, and the search it is marked with.
    shown: RefCell<Option<(Entry, String)>>,
}

struct Detail {
    pages: gtk::Stack,
    command: gtk::Label,
    about: gtk::Label,
    note: gtk::Label,
    text: gtk::TextView,
    copy_output: gtk::Button,
}

fn item(object: Option<glib::Object>) -> Option<Entry> {
    Some(object?.downcast::<glib::BoxedAnyObject>().ok()?.borrow::<Entry>().clone())
}

fn took(entry: &Entry) -> String {
    match entry.millis {
        0..1000 => "under 1 s".into(),
        millis => duration(Duration::from_millis(millis)),
    }
}

fn icon(entry: &Entry) -> (&'static str, &'static str) {
    match entry.status {
        _ if entry.failed() => ("window-close-symbolic", "error"),
        Some(_) if !entry.stopped => ("object-select-symbolic", "success"),
        _ => ("media-playback-stop-symbolic", "dim-label"),
    }
}

impl History {
    fn new(covo: &Rc<Covo>, saved: Option<u64>) -> Rc<Self> {
        let state = covo.state.borrow();
        let command = state.commands.iter().find(|c| Some(c.id) == saved);
        let title = command.map_or("History".to_owned(), |c| format!("History of {}", c.name()));

        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Search commands and output")
            .search_delay(200)
            .hexpand(true)
            .build();
        let scope = gtk::DropDown::from_strings(&["This project", "Everything"]);
        scope.set_visible(saved.is_none() && !state.projects.is_empty());
        let search = gtk::Box::builder()
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        search.append(&entry);
        search.append(&scope);

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::builder().model(&store).autoselect(false).build();
        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&rows(state.projects.clone()))
            .single_click_activate(true)
            .css_classes(["navigation-sidebar"])
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        let empty = adw::StatusPage::builder().css_classes(["compact"]).build();
        let pages = gtk::Stack::new();
        pages.add_named(&gtk::Box::new(gtk::Orientation::Vertical, 0), Some("loading"));
        pages.add_named(&scroller, Some("list"));
        pages.add_named(&empty, Some("empty"));

        let side = adw::ToolbarView::new();
        side.add_top_bar(&adw::HeaderBar::new());
        side.add_top_bar(&search);
        side.set_content(Some(&pages));

        let detail = Detail::new();
        let copy_command = gtk::Button::with_label("Copy command");
        let again = gtk::Button::with_label("Put in a new terminal");
        again.set_tooltip_text(Some("Written at the prompt, for you to run"));
        let delete = gtk::Button::from_icon_name("user-trash-symbolic");
        delete.set_tooltip_text(Some("Delete from the history"));
        let main = adw::ToolbarView::new();
        main.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        main.set_content(Some(&detail.build(&[&copy_command, &detail.copy_output, &again, &delete])));

        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(&side, &title))
            .content(&adw::NavigationPage::new(&main, "Output"))
            .min_sidebar_width(300.)
            .max_sidebar_width(380.)
            .sidebar_width_fraction(0.4)
            .build();
        let dialog = adw::Dialog::builder()
            .title(&title)
            .content_width(1000)
            .content_height(660)
            .width_request(320)
            .height_request(300)
            .child(&split)
            .build();
        let narrow = adw::BreakpointCondition::parse("max-width: 640sp").expect("it is valid");
        let narrow = adw::Breakpoint::new(narrow);
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        dialog.add_breakpoint(narrow);

        let this = Rc::new(Self {
            dialog,
            split,
            entry,
            scope,
            saved,
            project: covo.project.get(),
            store,
            selection,
            pages,
            empty,
            detail,
            turn: Arc::default(),
            shown: RefCell::default(),
        });
        drop(state);

        let with = |run: fn(&Rc<Self>, &Rc<Covo>)| {
            let (this, covo) = (Rc::downgrade(&this), Rc::downgrade(covo));
            move || {
                if let (Some(this), Some(covo)) = (this.upgrade(), covo.upgrade()) {
                    run(&this, &covo);
                }
            }
        };
        let refresh = with(|this, covo| this.refresh(covo));
        let each = refresh.clone();
        this.entry.connect_search_changed(move |_| each());
        this.scope.connect_selected_notify(move |_| refresh());
        let show = with(|this, _| this.show());
        this.selection.connect_selected_notify(move |_| show());
        let open = with(|this, _| this.split.set_show_content(true));
        list.connect_activate(move |_, _| open());
        let run = with(|this, covo| {
            if let Some((entry, _)) = &*this.shown.borrow() {
                covo.window.clipboard().set_text(&entry.command);
                covo.toast("Command copied");
            }
        });
        copy_command.connect_clicked(move |_| run());
        let run = with(|this, covo| {
            let buffer = this.detail.text.buffer();
            let (start, end) = buffer.bounds();
            covo.window.clipboard().set_text(&buffer.text(&start, &end, false));
            covo.toast("Output copied");
        });
        this.detail.copy_output.connect_clicked(move |_| run());
        let run = with(|this, covo| {
            let Some((entry, _)) = this.shown.borrow().clone() else { return };
            this.dialog.close();
            covo.request(Request::Open {
                folder: Some(expand(&entry.folder)),
                project: entry.project,
                text: Some(entry.command),
            });
        });
        again.connect_clicked(move |_| run());
        let run = with(|this, covo| {
            if let Some((entry, _)) = &*this.shown.borrow() {
                covo.request(Request::Forget { entries: vec![entry.id] });
            }
        });
        delete.connect_clicked(move |_| run());

        // The arrows move in the list while typing goes on.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (weak, view) = (Rc::downgrade(&this), list.downgrade());
        keys.connect_key_pressed(move |_, key, _, _| {
            use gtk::gdk::Key;
            let (Some(this), Some(view)) = (weak.upgrade(), view.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let at = match key {
                Key::Up => this.selection.selected().saturating_sub(1),
                Key::Down => this.selection.selected().saturating_add(1),
                _ => return glib::Propagation::Proceed,
            };
            if at < this.store.n_items() {
                view.scroll_to(at, gtk::ListScrollFlags::SELECT, None);
            }
            glib::Propagation::Stop
        });
        this.entry.add_controller(keys);
        let closing = this.dialog.downgrade();
        this.entry.connect_stop_search(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
        });
        this
    }

    /// Read everything again, away from the window's thread.
    fn refresh(self: &Rc<Self>, covo: &Covo) {
        let turn = self.turn.fetch_add(1, Ordering::Relaxed) + 1;
        let latest = self.turn.clone();
        let wanted = move || latest.load(Ordering::Relaxed) == turn;
        let query = self.entry.text().trim().to_owned();
        let (saved, project) = (self.saved, self.project);
        let everything = !self.scope.is_visible() || self.scope.selected() == 1;
        let off = covo.state.borrow().diary_days == 0;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let words = query.clone();
            let still = wanted.clone();
            let found = gio::spawn_blocking(move || {
                let dir = diary::default_dir();
                let mut entries = diary::list(&dir)?;
                entries.retain(|e| match saved {
                    Some(_) => e.saved == saved,
                    None => everything || e.project == project,
                });
                if words.is_empty() {
                    return Ok(Some(entries));
                }
                Ok(diary::search(&dir, entries, &words, still))
            });
            let found: std::io::Result<_> = found.await.unwrap_or(Ok(None));
            let Some(this) = this.upgrade().filter(|_| wanted()) else { return };
            match found {
                Ok(Some(entries)) => this.fill(entries, &query, off),
                Ok(None) => (),
                Err(error) => {
                    this.fill(Vec::new(), &query, off);
                    this.empty.set_title("The history cannot be read");
                    this.empty.set_description(Some(&error.to_string()));
                }
            }
        });
    }

    fn fill(self: &Rc<Self>, entries: Vec<Entry>, query: &str, off: bool) {
        let before = self.shown.borrow().as_ref().map(|s| s.0.id);
        let place = self.selection.selected();
        // The same one, or what took its place if it was deleted.
        let same = before.and_then(|id| entries.iter().position(|e| e.id == id));
        let last = entries.len().saturating_sub(1) as u32;
        let next = if before.is_some() && query.is_empty() { place.min(last) } else { 0 };
        let place = same.map_or(next, |at| at as u32);
        let none = entries.is_empty();
        let items: Vec<_> = entries.into_iter().map(glib::BoxedAnyObject::new).collect();
        self.store.splice(0, self.store.n_items(), &items);
        self.selection.set_selected(if none { gtk::INVALID_LIST_POSITION } else { place });
        self.show();

        let (title, description) = match () {
            _ if off => ("History is off", "Turn it on in Menu > Keep history"),
            _ if !query.is_empty() => ("Nothing found", ""),
            _ => ("Nothing yet", "Commands appear here when they end"),
        };
        self.empty.set_title(title);
        self.empty.set_description(Some(description));
        self.pages.set_visible_child_name(if none { "empty" } else { "list" });
    }

    /// Show the chosen one, unless it already is.
    fn show(self: &Rc<Self>) {
        let Some(entry) = item(self.selection.selected_item()) else {
            self.shown.replace(None);
            self.detail.pages.set_visible_child_name("none");
            return;
        };
        let query = self.entry.text().trim().to_lowercase();
        let same = |s: &(Entry, String)| s.0.id == entry.id && s.1 == query;
        if self.shown.borrow().as_ref().is_some_and(same) {
            // It may have moved in the files.
            self.shown.replace(Some((entry, query)));
            return;
        }
        self.shown.replace(Some((entry.clone(), query.clone())));
        self.detail.describe(&entry);
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let wanted = entry.clone();
            let text = gio::spawn_blocking(move || diary::output(&diary::default_dir(), &wanted));
            let text = text.await;
            let Some(this) = this.upgrade() else { return };
            let current = this.shown.borrow().as_ref().is_some_and(|s| s.0.id == entry.id && s.1 == query);
            if current {
                this.detail.fill(&entry, text.ok().and_then(Result::ok), &query);
            }
        });
    }
}

impl Detail {
    fn new() -> Self {
        let text = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .monospace(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(12)
            .right_margin(12)
            .build();
        let found = gtk::TextTag::builder().name("found").background("#f9f06b").foreground("#000000");
        text.buffer().tag_table().add(&found.build());
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .css_classes(classes.to_vec())
                .build()
        };
        let command = label(&["monospace", "heading"]);
        command.set_selectable(true);
        command.set_can_focus(false);
        command.set_lines(6);
        command.set_ellipsize(pango::EllipsizeMode::End);
        Self {
            pages: gtk::Stack::new(),
            command,
            about: label(&["caption", "dim-label"]),
            note: label(&["caption", "dim-label"]),
            text,
            copy_output: gtk::Button::with_label("Copy output"),
        }
    }

    fn build(&self, buttons: &[&gtk::Button]) -> gtk::Stack {
        let actions = adw::WrapBox::builder().child_spacing(6).line_spacing(6).build();
        buttons.iter().for_each(|b| actions.append(*b));
        let top = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(12)
            .build();
        for part in [self.command.upcast_ref(), self.about.upcast_ref(), actions.upcast_ref::<gtk::Widget>(), self.note.upcast_ref()] {
            top.append(part);
        }
        let scroller = gtk::ScrolledWindow::builder().vexpand(true).child(&self.text).build();
        let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
        all.append(&top);
        all.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        all.append(&scroller);
        self.pages.add_named(&gtk::Box::new(gtk::Orientation::Vertical, 0), Some("none"));
        self.pages.add_named(&all, Some("entry"));
        self.pages.clone()
    }

    fn describe(&self, entry: &Entry) {
        self.command.set_text(&entry.command);
        let how = match entry.status {
            None => "Closed before it ended".to_owned(),
            _ if entry.stopped => "Stopped by you".to_owned(),
            Some(0) => "Ended well".to_owned(),
            Some(status) => format!("Failed with code {status}"),
        };
        let when = schedule::past(entry.at(), schedule::now());
        let mut about = vec![how, when, format!("Took {}", took(entry))];
        about.extend((!entry.folder.is_empty()).then(|| entry.folder.clone()));
        self.about.set_text(&about.join(" · "));
        self.pages.set_visible_child_name("entry");
    }

    fn fill(&self, entry: &Entry, text: Option<String>, query: &str) {
        let note = match &text {
            None => "The output cannot be read",
            Some(text) if text.is_empty() && !entry.cut => "No output",
            Some(_) if entry.cut => "Only the end of the output was kept",
            Some(_) => "",
        };
        self.note.set_text(note);
        self.note.set_visible(!note.is_empty());
        let text = text.unwrap_or_default();
        self.copy_output.set_sensitive(!text.is_empty());
        let buffer = self.text.buffer();
        buffer.set_text(&text);

        let mut first: Option<gtk::TextIter> = None;
        let mut left = MOST_MATCHES;
        for word in query.split_whitespace() {
            let mut from = buffer.start_iter();
            let flags = gtk::TextSearchFlags::CASE_INSENSITIVE;
            while left > 0
                && let Some((start, end)) = from.forward_search(word, flags, None)
            {
                buffer.apply_tag_by_name("found", &start, &end);
                if first.is_none_or(|f| start.offset() < f.offset()) {
                    first = Some(start);
                }
                from = end;
                left -= 1;
            }
        }
        // Without a match the end is what matters: that is where errors are.
        if let Some(old) = buffer.mark("place") {
            buffer.delete_mark(&old);
        }
        let place = first.unwrap_or_else(|| buffer.end_iter());
        buffer.place_cursor(&place);
        let mark = buffer.create_mark(Some("place"), &place, true);
        self.text.scroll_to_mark(&mark, 0.1, false, 0., 0.);
        // The height of long texts is only known a little later.
        for delay in [50, 250] {
            let (text, mark) = (self.text.downgrade(), mark.downgrade());
            glib::timeout_add_local_once(Duration::from_millis(delay), move || {
                if let (Some(text), Some(mark)) = (text.upgrade(), mark.upgrade())
                    && !mark.is_deleted()
                {
                    text.scroll_to_mark(&mark, 0.1, false, 0., 0.);
                }
            });
        }
    }
}

fn rows(projects: Vec<Project>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(row) = object.downcast_ref::<gtk::ListItem>() else { return };
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.)
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes(classes.to_vec())
                .build()
        };
        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.append(&label(&[]));
        text.append(&label(&["caption", "dim-label"]));
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.add_css_class("terminal-row");
        content.append(&gtk::Image::new());
        content.append(&text);
        row.set_child(Some(&content));
    });
    factory.connect_bind(move |_, object| {
        let Some(row) = object.downcast_ref::<gtk::ListItem>() else { return };
        let (Some(entry), Some(content)) = (item(row.item()), row.child()) else { return };
        let image = content.first_child().and_downcast::<gtk::Image>();
        let text = content.last_child();
        let title = text.as_ref().and_then(|t| t.first_child()).and_downcast::<gtk::Label>();
        let about = text.as_ref().and_then(|t| t.last_child()).and_downcast::<gtk::Label>();
        let (Some(image), Some(title), Some(about)) = (image, title, about) else { return };
        let (name, class) = icon(&entry);
        image.set_icon_name(Some(name));
        image.set_css_classes(&[class]);
        let command = entry.command.lines().next().unwrap_or_default();
        title.set_text(entry.name.as_deref().unwrap_or(command));
        let mut words = vec![schedule::past(entry.at(), schedule::now()), took(&entry)];
        let project = projects.iter().find(|p| Some(p.id) == entry.project);
        words.extend(project.map(|p| p.name.clone()));
        about.set_text(&words.join(" · "));
    });
    factory
}

impl Covo {
    pub(super) fn show_history(self: &Rc<Self>, saved: Option<u64>) {
        if self.revision.get() < 8 {
            self.toast("To use it, finish the update: Menu > Stop everything and quit");
            return;
        }
        if self.history.borrow().is_some() {
            return;
        }
        let history = History::new(self, saved);
        history.refresh(self);
        let covo = Rc::downgrade(self);
        history.dialog.connect_closed(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.history.replace(None);
                covo.focus_terminal();
            }
        });
        history.dialog.present(Some(&self.window));
        history.dialog.set_focus(Some(&history.entry));
        self.history.replace(Some(history));
    }

    pub(super) fn update_history(&self) {
        if let Some(history) = &*self.history.borrow() {
            history.refresh(self);
        }
    }

    pub(super) fn keep_history(self: &Rc<Self>, days: u32) {
        let before = self.state.borrow().diary_days;
        let covo = self.clone();
        let change = move || covo.request(Request::DiaryDays { days });
        if days == 0 && before > 0 {
            let body = "Commands and output recorded so far will be deleted.";
            self.confirm("Turn history off?", body, "Turn off and delete", change);
        } else if days < before {
            let body = format!("What is older than {days} days will be deleted.");
            self.confirm("Keep less history?", &body, "Delete older", change);
        } else {
            change();
        }
    }
}
