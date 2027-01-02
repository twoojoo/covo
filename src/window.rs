//! The only window: terminals on the left, the selected one on the right.
//! It shows what the daemon says and passes on what the user asks.

use std::cell::{Cell, Ref, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use covo_core::ports::{self, Holder};
use covo_core::proto::{PROTOCOL, Reply, Request, State, Status, TabInfo};
use covo_core::saved::{Command, Project, expand, project_of, shorten};
use covo_core::schedule;
use covo_core::status::Outcome;
use gtk::{gio, glib, pango};

use crate::remote::{Link, News};
use crate::summon::summon;
use crate::switcher;
use crate::view::TermView;
use automatic::Automatic;
use panes::{Panes, Shown};

mod automatic;
mod everywhere;
mod history;
mod panes;
mod sidebar;
mod swipe;

/// How long the background service may take to come back when it is meant to.
const RESTART_LIMIT: Duration = Duration::from_secs(15);

struct Tab {
    id: u64,
    info: RefCell<TabInfo>,
    view: TermView,
    page: gtk::Box,
    row: gtk::ListBoxRow,
    dot: gtk::Box,
    label: gtk::Label,
    folder: gtk::Label,
    port: gtk::Button,
}

impl Tab {
    fn info(&self) -> Ref<'_, TabInfo> {
        self.info.borrow()
    }

    fn running(&self) -> bool {
        self.info().status == Status::Running
    }
}

pub struct Covo {
    app: adw::Application,
    window: adw::ApplicationWindow,
    selector: sidebar::Selector,
    together: sidebar::Together,
    /// What is in the sidebar below the selector.
    slide: swipe::Slide,
    /// Terminals of the project in view, except those of saved commands.
    list: gtk::ListBox,
    commands: gtk::ListBox,
    /// All that is in the lists, in order.
    rows: RefCell<Vec<sidebar::Row>>,
    folders: gio::Menu,
    star: gtk::Button,
    toasts: adw::ToastOverlay,
    panes: Panes,
    title: adw::WindowTitle,
    restart: gtk::Button,
    stop: gtk::Button,
    find_bar: gtk::SearchBar,
    find_entry: gtk::SearchEntry,
    /// The terminal it searches.
    finding: Cell<Option<u64>>,
    /// Steps from the system's font size.
    zoom: Cell<i32>,
    tabs: RefCell<Vec<Rc<Tab>>>,
    /// The project in view. None is what is in no project.
    project: Cell<Option<u64>>,
    /// The terminals in view, always of the project in view.
    shown: Cell<Shown>,
    /// What was last in view in each project.
    shown_before: RefCell<HashMap<Option<u64>, Shown>>,
    /// A new terminal was asked for, to go next to the one in front: below, if true.
    wants_beside: Cell<Option<bool>>,
    /// Projects in view before this one, the latest first.
    recent: RefCell<Vec<Option<u64>>>,
    /// The terminal moved to another project, to go after it once it is there.
    following: Cell<Option<(u64, Option<u64>)>>,
    /// The row being dragged.
    dragged: Cell<Option<sidebar::Entry>>,
    /// As last told by the daemon.
    state: RefCell<State>,
    link: RefCell<Option<Link>>,
    connected: Cell<Instant>,
    /// What the daemon can do.
    revision: Cell<u32>,
    /// Whether the daemon told its state since connecting.
    loaded: Cell<bool>,
    /// A new terminal was asked for before that.
    wants_new: Cell<bool>,
    wants_folder: RefCell<Option<PathBuf>>,
    /// The user agreed to end the old daemon.
    restarting: Cell<Option<Instant>>,
    /// Closed a moment ago, with the message that offers them back.
    discarded: RefCell<Option<(adw::Toast, Vec<u64>)>>,
    /// While it is open.
    history: RefCell<Option<Rc<history::History>>>,
    everywhere: RefCell<Option<Rc<everywhere::Everywhere>>>,
    /// The line to go to, chosen among those found in every terminal.
    target: RefCell<Option<everywhere::Target>>,
}

impl Covo {
    pub fn start(app: &adw::Application) {
        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("no display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let selector = sidebar::Selector::new();
        let list = sidebar::new_list();
        let commands = sidebar::new_list();

        let folders = gio::Menu::new();
        let add = adw::SplitButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("New terminal (Ctrl+Shift+T)")
            .dropdown_tooltip("More to add")
            .menu_model(&folders)
            .action_name("win.new")
            .build();
        // Centered under the arrow, it would stick out of the window.
        if let Some(popover) = add.popover() {
            popover.set_halign(gtk::Align::Start);
        }
        let menu = gio::Menu::new();
        let unused = gio::Menu::new();
        for (label, secs) in
            [("After 1 minute", 60), ("After 5 minutes", 300), ("After 30 minutes", 1800), ("Never", 0)]
        {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some("app.close-unused"), Some(&secs.to_variant()));
            unused.append_item(&item);
        }
        menu.append(Some("Find…"), Some("win.find"));
        menu.append(Some("Find in all terminals…"), Some("win.find-everywhere"));
        menu.append(Some("Go to…"), Some("win.go-to"));
        menu.append(Some("Ports…"), Some("win.ports"));
        menu.append(Some("Split right"), Some("win.split-right"));
        menu.append(Some("Split down"), Some("win.split-down"));
        let keep = gio::Menu::new();
        for (label, days) in [("7 days", 7), ("30 days", 30), ("90 days", 90), ("Off", 0)] {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some("app.keep-history"), Some(&days.to_variant()));
            keep.append_item(&item);
        }
        menu.append(Some("History…"), Some("win.history"));
        menu.append_submenu(Some("Keep history"), &keep);
        menu.append_submenu(Some("Close unused terminals"), &unused);
        menu.append(Some("Reopen terminals"), Some("app.reopen"));
        menu.append(Some("Stop everything and quit"), Some("app.stop-all"));
        let menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Menu")
            .menu_model(&menu)
            .build();
        let side_header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new("Covo", ""))
            .show_end_title_buttons(false)
            .build();
        side_header.pack_start(&add);
        side_header.pack_end(&menu);
        let sidebar = adw::ToolbarView::new();
        sidebar.add_top_bar(&side_header);
        sidebar.add_top_bar(&selector.button);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        let hint = gtk::Label::builder()
            .label("Save commands here to start them with one click")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .css_classes(["caption", "dim-label"])
            .build();
        commands.set_placeholder(Some(&hint));
        let heading =
            gtk::Label::builder().label("Commands").xalign(0.).hexpand(true).build();
        heading.set_css_classes(&["caption-heading", "dim-label"]);
        let add_command = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Save a command")
            .action_name("win.add-command")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular", "small"])
            .build();
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        bar.set_margin_start(14);
        bar.set_margin_end(6);
        bar.set_margin_top(4);
        bar.append(&heading);
        let together = sidebar::Together::new();
        bar.append(&together.stop);
        bar.append(&together.start);
        bar.append(&add_command);
        let commands_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(260)
            .child(&commands)
            .build();
        let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
        side.append(&scroller);
        side.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        side.append(&bar);
        side.append(&commands_scroller);
        let slide = swipe::Slide::new(&side);
        sidebar.set_content(Some(&slide));

        let title = adw::WindowTitle::new("Covo", "");
        let restart = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .action_name("win.restart")
            .build();
        let stop = gtk::Button::builder()
            .icon_name("media-playback-stop-symbolic")
            .action_name("win.stop")
            .build();
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let star = gtk::Button::builder().action_name("win.toggle-folder").build();
        header.pack_start(&star);
        header.pack_end(&stop);
        header.pack_end(&restart);

        let new = gtk::Button::builder()
            .label("New terminal")
            .halign(gtk::Align::Center)
            .action_name("win.new")
            .css_classes(["pill", "suggested-action"])
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("utilities-terminal-symbolic")
            .title("No terminals")
            .child(&new)
            .build();
        let panes = Panes::new(&empty);
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        let find_entry = gtk::SearchEntry::builder()
            .placeholder_text("Find in this terminal")
            .search_delay(50)
            .width_chars(28)
            .build();
        let find_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        find_box.append(&find_entry);
        for (icon, tooltip, action) in [
            ("go-up-symbolic", "Older (Enter)", "win.find-older"),
            ("go-down-symbolic", "Newer (Shift+Enter)", "win.find-newer"),
        ] {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .action_name(action)
                .css_classes(["flat"])
                .build();
            find_box.append(&button);
        }
        let everywhere = gtk::Button::builder()
            .label("All terminals")
            .tooltip_text("Find in all terminals (Ctrl+Shift+F again)")
            .action_name("win.find-everywhere")
            .css_classes(["flat"])
            .build();
        find_box.append(&everywhere);
        let find_bar = gtk::SearchBar::builder().child(&find_box).show_close_button(true).build();
        find_bar.connect_entry(&find_entry);
        content.add_top_bar(&find_bar);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&panes.paned));
        content.set_content(Some(&toasts));

        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(&sidebar, "Covo"))
            .content(&adw::NavigationPage::new(&content, "Terminal"))
            .min_sidebar_width(200.)
            .max_sidebar_width(280.)
            .build();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Covo")
            .default_width(1000)
            .default_height(620)
            .width_request(560)
            .height_request(300)
            .content(&split)
            .build();

        let covo = Rc::new(Self {
            app: app.clone(),
            window,
            selector,
            together,
            slide,
            list,
            commands,
            rows: RefCell::default(),
            folders,
            star,
            toasts,
            panes,
            title,
            restart,
            stop,
            find_bar,
            find_entry,
            finding: Cell::default(),
            zoom: Cell::new(load_zoom()),
            tabs: RefCell::default(),
            project: Cell::default(),
            shown: Cell::default(),
            shown_before: RefCell::default(),
            wants_beside: Cell::default(),
            recent: RefCell::default(),
            following: Cell::default(),
            dragged: Cell::default(),
            state: RefCell::default(),
            link: RefCell::default(),
            connected: Cell::new(Instant::now()),
            revision: Cell::default(),
            history: RefCell::default(),
            everywhere: RefCell::default(),
            target: RefCell::default(),
            loaded: Cell::new(false),
            wants_new: Cell::new(false),
            wants_folder: RefCell::default(),
            restarting: Cell::default(),
            discarded: RefCell::default(),
        });
        covo.setup();
        covo.setup_swipe(&sidebar);
        covo.connect();
    }

    fn setup(self: &Rc<Self>) {
        let action = |name: &str, accels: &[&str], run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            let covo = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(covo) = covo.upgrade() {
                    run(&covo)
                }
            });
            self.window.add_action(&action);
            self.app.set_accels_for_action(&format!("win.{name}"), accels);
        };
        action("new", &["<Ctrl><Shift>t"], |c| c.open());
        action("add-command", &[], |c| c.edit_command(c.suggested_command()));
        action("add-project", &[], |c| c.edit_project(Project::default(), None));
        action("edit-project", &[], |c| {
            if let Some(project) = c.project_named(c.project.get()) {
                c.edit_project(project, None);
            }
        });
        action("previous-project", &["<Ctrl><Shift>Page_Up"], |c| c.step_project(-1));
        action("next-project", &["<Ctrl><Shift>Page_Down"], |c| c.step_project(1));
        action("toggle-folder", &[], |c| c.star());
        action("close", &["<Ctrl>w", "<Ctrl><Shift>w"], |c| {
            if let Some(tab) = c.selected() {
                c.ask_close(&tab)
            }
        });
        action("copy", &["<Ctrl><Shift>c"], |c| {
            if let Some(tab) = c.selected() {
                tab.view.copy()
            }
        });
        action("paste", &["<Ctrl><Shift>v"], |c| {
            if let Some(tab) = c.selected() {
                tab.view.paste()
            }
        });
        action("copy-output", &["<Ctrl><Shift>l"], |c| {
            if c.revision.get() < 12 {
                c.toast("To use it, finish the update: Menu > Stop everything and quit");
            } else if let Some(tab) = c.selected() {
                c.request(Request::CopyOutput { id: tab.id });
            }
        });
        action("history", &["<Ctrl><Shift>h"], |c| c.show_history(None));
        action("restart", &[], |c| {
            if let Some(tab) = c.selected() {
                c.request(Request::Restart { id: tab.id });
                tab.view.grab_focus();
            }
        });
        action("stop", &[], |c| {
            if let Some(tab) = c.selected() {
                c.request(Request::Stop { id: tab.id });
                tab.view.grab_focus();
            }
        });
        action("split-right", &["<Ctrl><Shift>d"], |c| c.split(false));
        action("split-down", &["<Ctrl><Shift>e"], |c| c.split(true));
        action("other-pane", &["<Ctrl><Shift>o"], |c| c.focus_other());
        action("find", &["<Ctrl><Shift>f"], |c| c.open_find());
        action("find-everywhere", &[], |c| c.find_everywhere());
        action("find-older", &[], |c| c.find(Some(true)));
        action("find-newer", &[], |c| c.find(Some(false)));
        action("go-to", &["<Ctrl>k"], |c| c.go_to(""));
        action("ports", &[], |c| c.go_to(":"));
        action("move-to-project", &["<Ctrl><Shift>m"], |c| c.choose_project());
        action("zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"], |c| {
            c.set_zoom(c.zoom.get() + 1)
        });
        action("zoom-out", &["<Ctrl>minus", "<Ctrl>KP_Subtract"], |c| c.set_zoom(c.zoom.get() - 1));
        action("zoom-reset", &["<Ctrl>0", "<Ctrl>KP_0"], |c| c.set_zoom(0));
        action("previous", &["<Ctrl>Page_Up"], |c| c.step(-1));
        action("next", &["<Ctrl>Page_Down"], |c| c.step(1));

        let open_folder = gio::SimpleAction::new("open-folder", Some(glib::VariantTy::STRING));
        let covo = Rc::downgrade(self);
        open_folder.connect_activate(move |_, folder| {
            if let (Some(covo), Some(folder)) = (covo.upgrade(), folder.and_then(|f| f.str())) {
                covo.open_folder(folder);
            }
        });
        self.window.add_action(&open_folder);

        let covo = Rc::downgrade(self);
        self.find_entry.connect_search_changed(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.find(None);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let covo = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            use gtk::gdk::{Key, ModifierType};
            if !matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter) {
                return glib::Propagation::Proceed;
            }
            if let Some(covo) = covo.upgrade() {
                covo.find(Some(!mods.contains(ModifierType::SHIFT_MASK)));
            }
            glib::Propagation::Stop
        });
        self.find_entry.add_controller(keys);
        let covo = Rc::downgrade(self);
        self.find_bar.connect_search_mode_enabled_notify(move |bar| {
            if let Some(covo) = covo.upgrade().filter(|_| !bar.is_search_mode()) {
                covo.end_find();
            }
        });

        // Only the window ends: the daemon and its terminals go on.
        let quit = gio::SimpleAction::new("quit", None);
        let app = self.app.clone();
        quit.connect_activate(move |_, _| app.quit());
        self.app.add_action(&quit);
        self.app.set_accels_for_action("app.quit", &["<Ctrl><Shift>q"]);

        let stop_all = gio::SimpleAction::new("stop-all", None);
        let covo = self.clone();
        stop_all.connect_activate(move |_, _| covo.ask_stop_all());
        self.app.add_action(&stop_all);

        // Off until the daemon says what the setting is.
        let close_unused =
            gio::SimpleAction::new_stateful("close-unused", Some(glib::VariantTy::INT32), &(-1).to_variant());
        close_unused.set_enabled(false);
        let covo = self.clone();
        close_unused.connect_activate(move |_, secs| {
            if let Some(secs) = secs.and_then(|s| s.get::<i32>()) {
                covo.request(Request::CloseUnused { secs: secs.max(0) as u32 });
            }
        });
        self.app.add_action(&close_unused);

        let keep_history =
            gio::SimpleAction::new_stateful("keep-history", Some(glib::VariantTy::INT32), &(-1).to_variant());
        keep_history.set_enabled(false);
        let covo = self.clone();
        keep_history.connect_activate(move |_, days| {
            if let Some(days) = days.and_then(|d| d.get::<i32>()) {
                covo.keep_history(days.max(0) as u32);
            }
        });
        self.app.add_action(&keep_history);

        // Whether terminals come back after a logout.
        let reopen = gio::SimpleAction::new_stateful("reopen", None, &false.to_variant());
        reopen.set_enabled(false);
        let covo = self.clone();
        reopen.connect_activate(move |_, _| {
            let on = !covo.state.borrow().reopen;
            covo.request(Request::Reopen { on });
        });
        self.app.add_action(&reopen);

        // "covo --new-tab", meant for a desktop shortcut.
        let new_tab = gio::SimpleAction::new("new-tab", None);
        let covo = self.clone();
        new_tab.connect_activate(move |_, _| {
            covo.open();
            summon(&covo.window);
        });
        self.app.add_action(&new_tab);

        // "covo <folder>".
        let new_tab_in = gio::SimpleAction::new("new-tab-in", Some(glib::VariantTy::STRING));
        let covo = self.clone();
        new_tab_in.connect_activate(move |_, folder| {
            if let Some(folder) = folder.and_then(|f| f.str()) {
                covo.open_in(folder.into());
                summon(&covo.window);
            }
        });
        self.app.add_action(&new_tab_in);

        // Clicking a notification.
        let show = gio::SimpleAction::new("show", Some(glib::VariantTy::UINT64));
        let covo = self.clone();
        show.connect_activate(move |_, id| {
            let id = id.and_then(|id| id.get::<u64>());
            if let Some(tab) = id.and_then(|id| covo.tab(id)) {
                let info = tab.info().clone();
                match info.saved {
                    // Out of sight, or started by its schedule: ask for it as a click would.
                    Some(command) if info.hidden => covo.request(Request::Launch { command }),
                    _ => covo.show_tab(info.id),
                }
            }
            covo.window.present();
        });
        self.app.add_action(&show);

        let covo = self.clone();
        self.app.connect_activate(move |_| {
            if covo.loaded.get() && covo.none_visible() {
                covo.open();
            }
            summon(&covo.window);
        });

        self.setup_sidebar();
        let covo = self.clone();
        self.window.connect_is_active_notify(move |_| {
            for tab in covo.visible_tabs().iter().filter(|_| covo.window.is_active()) {
                covo.app.withdraw_notification(&tab.id.to_string());
            }
            covo.tell_seen();
        });
        let covo = Rc::downgrade(self);
        adw::StyleManager::default().connect_dark_notify(move |style| {
            if let Some(covo) = covo.upgrade() {
                covo.request(Request::Theme { dark: style.is_dark() });
            }
        });
    }

    // ---- Daemon ----------------------------------------------------------

    fn request(&self, request: Request) {
        if let Some(link) = &*self.link.borrow() {
            link.request(&request);
        }
    }

    fn connect(self: &Rc<Self>) {
        self.loaded.set(false);
        self.connected.set(Instant::now());
        let (link, news) = match Link::open() {
            Ok(opened) => opened,
            Err(error) => {
                self.fail(&format!("The background service does not start: {error}"));
                return;
            }
        };
        self.link.replace(Some(link));
        self.request(Request::Theme { dark: adw::StyleManager::default().is_dark() });
        let covo = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(news) = news.recv().await {
                let Some(covo) = covo.upgrade() else { break };
                if matches!(news, News::Lost) {
                    covo.lost();
                    break;
                }
                covo.handle(news);
            }
        });
    }

    /// The daemon ended: every terminal is gone with it.
    fn lost(self: &Rc<Self>) {
        self.link.replace(None);
        self.apply(State::default());
        // Perhaps more than once: the previous one may still accept connections as it leaves.
        if self.restarting.get().is_some_and(|at| at.elapsed() < RESTART_LIMIT) {
            self.connect();
        } else if self.connected.get().elapsed() < Duration::from_secs(5) {
            self.fail("The background service stopped right after starting.");
        } else {
            self.connect();
            self.toast("The background service crashed: its terminals were closed");
        }
    }

    fn fail(&self, text: &str) {
        let dialog = adw::AlertDialog::new(Some("Covo cannot continue"), Some(text));
        dialog.add_response("quit", "Quit");
        let app = self.app.clone();
        dialog.connect_response(None, move |_, _| app.quit());
        dialog.present(Some(&self.window));
    }

    fn handle(self: &Rc<Self>, news: News) {
        match news {
            News::Changed(id) => {
                if let Some(tab) = self.tab(id) {
                    tab.view.refresh();
                    self.aim(false);
                } else if let Some(link) = &*self.link.borrow() {
                    // Just closed. If it comes back it must start afresh.
                    link.forget(id);
                }
            }
            News::Clipboard(text) => self.window.clipboard().set_text(&text),
            News::Reply(Reply::Hello { protocol, .. }) if protocol != PROTOCOL => {
                self.ask_update()
            }
            News::Reply(Reply::Hello { revision, .. }) => {
                self.revision.set(revision);
                self.restarting.set(None);
                // It may be from before an update.
                if revision >= 11 {
                    self.request(Request::Update);
                }
            }
            // With all its terminals: they will be there when the connection is back.
            News::Reply(Reply::Updating) => self.restarting.set(Some(Instant::now())),
            News::Reply(Reply::State(state)) => {
                self.apply(state);
                if !self.loaded.replace(true) {
                    if let Some(folder) = self.wants_folder.take() {
                        self.open_in(folder);
                    } else if self.wants_new.replace(false) || self.none_visible() {
                        self.open();
                    }
                }
            }
            News::Reply(Reply::Select { id }) => self.show_asked(id),
            News::Reply(Reply::Notice { title, body, tab }) => self.notice(&title, &body, tab),
            News::Reply(Reply::Output { text, cut }) => self.copy_output(&text, cut),
            News::Reply(Reply::Found { turn, tabs }) => self.found_everywhere(turn, tabs),
            News::Reply(Reply::Problem { text }) => {
                self.wants_beside.set(None);
                self.toast(&text);
            }
            News::Reply(_) | News::Lost => (),
        }
    }

    /// What ended in the terminals in view is no news any more.
    fn tell_seen(&self) {
        if !self.window.is_active() {
            return;
        }
        for tab in self.visible_tabs().iter().filter(|t| t.info().outcome.is_some()) {
            self.request(Request::Seen { id: tab.id });
        }
    }

    /// The daemon is from before an update that changed how they talk.
    fn ask_update(self: &Rc<Self>) {
        let dialog = adw::AlertDialog::new(
            Some("Covo was updated"),
            Some(
                "Open terminals still run on the previous version. \
                 They must be stopped to use the new one.",
            ),
        );
        dialog.add_responses(&[("quit", "Not now"), ("ok", "Stop everything and restart")]);
        dialog.set_prefer_wide_layout(true);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("quit"));
        dialog.set_close_response("quit");
        let covo = self.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "ok" {
                covo.restarting.set(Some(Instant::now()));
                covo.request(Request::Shutdown);
            } else {
                covo.app.quit();
            }
        });
        dialog.present(Some(&self.window));
    }

    fn notice(&self, title: &str, body: &str, tab: Option<u64>) {
        let looking = tab.is_some_and(|id| self.shown.get().has(id));
        if looking && self.window.is_active() {
            return;
        }
        // Even with the window in front: the user may have left the desk, and this one stays.
        let note = gio::Notification::new(title);
        note.set_body(Some(body));
        if let Some(id) = tab {
            note.set_default_action_and_target_value("app.show", Some(&id.to_variant()));
        }
        let id = tab.map_or_else(|| title.to_owned(), |id| id.to_string());
        self.app.send_notification(Some(&id), &note);
    }

    /// Bring the window up to date.
    fn apply(self: &Rc<Self>, state: State) {
        let old = self.state.replace(state.clone());
        let before = self.project.get();

        let exists = |id: Option<u64>| id.is_none() || state.projects.iter().any(|p| Some(p.id) == id);
        let new = state.projects.iter().find(|p| !old.projects.iter().any(|o| o.id == p.id));
        if !self.loaded.get() {
            let front = state.tabs.iter().find(|t| Some(t.id) == state.selected);
            let last = load_project().filter(|id| exists(*id));
            let project = last.unwrap_or(front.and_then(|t| t.project));
            // Better a project than nothing.
            let first = state.projects.first().filter(|_| !sidebar::has_other(&state));
            self.project.set(project.or(first.map(|p| p.id)));
        } else if let Some(new) = new {
            // Just made by the user.
            self.set_project(Some(new.id));
        } else if !exists(self.project.get()) {
            self.project.set(None);
        }
        // Where to go if the terminal in front is about to leave the list.
        let next = self.selected().and_then(|t| self.near(&t, &state));

        for info in &state.tabs {
            match self.tab(info.id) {
                Some(tab) => {
                    tab.info.replace(info.clone());
                }
                None => self.add(info),
            }
        }
        let place = |t: &Rc<Tab>| state.tabs.iter().position(|i| i.id == t.id);
        let mut gone = self.tabs.take();
        let mut tabs: Vec<_> = gone.extract_if(.., |t| place(t).is_some()).collect();
        tabs.sort_by_key(place);
        self.tabs.replace(tabs.clone());
        self.sync_rows();
        for tab in gone {
            self.app.withdraw_notification(&tab.id.to_string());
            self.panes.remove(&tab.page);
            if let Some(link) = &*self.link.borrow() {
                link.forget(tab.id);
            }
        }
        for tab in &tabs {
            self.update(tab);
        }
        if self.selected().is_none_or(|t| !self.in_view(&t)) {
            // The other one in view, if there is one, takes all the room.
            let other = self.other().filter(|t| self.in_view(t)).map(|t| t.id);
            let next = next.or(state.selected.filter(|_| !self.loaded.get()));
            self.bring(other.or(next));
        } else if self.project.get() != before {
            self.bring(None);
        }
        if let Some((id, project)) = self.following.get()
            && self.tab(id).is_none_or(|t| t.info().project == project)
        {
            self.following.set(None);
            self.show_tab(id);
        }
        self.check_shown();
        self.tell_seen();

        let action = self.app.lookup_action("close-unused");
        if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
            action.set_enabled(self.revision.get() >= 2);
            action.set_state(&(state.close_unused_secs as i32).to_variant());
        }
        let action = self.app.lookup_action("keep-history");
        if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
            action.set_enabled(self.revision.get() >= 8);
            action.set_state(&(state.diary_days as i32).to_variant());
        }
        let action = self.app.lookup_action("reopen");
        if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
            action.set_enabled(self.revision.get() >= 11);
            action.set_state(&state.reopen.to_variant());
        }
        if (old.diary, old.diary_days) != (state.diary, state.diary_days) {
            // Once the new state is in place.
            let covo = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(covo) = covo.upgrade() {
                    covo.update_history();
                }
            });
        }
        if old.folders != state.folders || self.folders.n_items() == 0 {
            self.fill_folders();
        }
        if old.projects != state.projects {
            if let Some(tab) = self.selected() {
                self.update_header(&tab);
            }
        }
    }

    // ---- Finding things --------------------------------------------------

    /// Again, look in every terminal.
    fn open_find(self: &Rc<Self>) {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        if self.finding.get().is_some() && focus.is_some_and(|f| f.is_ancestor(&self.find_entry)) {
            return self.find_everywhere();
        }
        let Some(tab) = self.selected().filter(|_| self.window.visible_dialog().is_none()) else {
            return;
        };
        self.finding.set(Some(tab.id));
        self.find_bar.set_search_mode(true);
        self.find_entry.grab_focus();
        self.find_entry.select_region(0, -1);
    }

    /// Look for what is in the field, then go to an older or newer match if asked.
    fn find(&self, older: Option<bool>) {
        let Some(tab) = self.finding.get().and_then(|id| self.tab(id)) else { return };
        let text = self.find_entry.text();
        let found = match older {
            Some(older) if tab.view.is_finding(&text) => tab.view.find_next(older),
            None if tab.view.is_finding(&text) => return,
            _ => tab.view.find(&text),
        };
        if found {
            self.find_entry.remove_css_class("error");
        } else {
            self.find_entry.add_css_class("error");
        }
    }

    fn end_find(&self) {
        if let Some(tab) = self.finding.take().and_then(|id| self.tab(id)) {
            tab.view.end_find();
        }
        self.find_entry.set_text("");
        self.find_entry.remove_css_class("error");
        self.focus_terminal();
    }

    fn set_zoom(&self, zoom: i32) {
        let zoom = clamp_zoom(zoom);
        if self.zoom.replace(zoom) == zoom {
            return;
        }
        for tab in self.tabs.borrow().iter() {
            tab.view.set_zoom(font_scale(zoom));
        }
        if let Err(error) = store("zoom", zoom) {
            self.toast(&format!("Could not save the text size: {error}"));
        }
    }

    /// The other ports in use, to tell who has one: only found by number.
    fn port_items(self: &Rc<Self>, state: &State) -> Vec<switcher::Item> {
        let roots: Vec<_> = state.tabs.iter().map(|t| t.root).collect();
        // An older daemon does not tell which terminals they belong to.
        if roots.contains(&0) {
            return Vec::new();
        }
        let mut items = Vec::new();
        for (port, holder) in ports::all(&roots) {
            let tab = match holder {
                Holder::Terminal(root) => state.tabs.iter().find(|t| t.root == root),
                _ => None,
            };
            let (detail, kind) = match (&holder, tab) {
                (_, Some(tab)) => (in_project(state, tab.project, tab.name.clone()), "Port"),
                (Holder::Program(name), _) => (name.clone(), "Outside Covo"),
                _ => ("The system or another user".to_owned(), "Outside Covo"),
            };
            let covo = Rc::downgrade(self);
            let saved = tab.and_then(|t| t.saved);
            let saved = saved.filter(|id| state.commands.iter().any(|c| c.id == *id));
            let id = tab.map(|t| t.id);
            let run = move || {
                let Some(covo) = covo.upgrade() else { return };
                match (saved, id) {
                    // Its terminal may be out of sight.
                    (Some(command), _) => covo.request(Request::Launch { command }),
                    (_, Some(id)) => covo.show_tab(id),
                    _ => covo.open_port(port),
                }
            };
            let covo = Rc::downgrade(self);
            let open = move || {
                if let Some(covo) = covo.upgrade() {
                    covo.open_port(port);
                }
            };
            let (icon, verb) = match ports::is_web(port) {
                true => ("web-browser-symbolic", "Open"),
                false => ("edit-copy-symbolic", "Copy"),
            };
            items.push(switcher::Item {
                icon: "network-server-symbolic",
                name: format!(":{port}"),
                detail,
                kind,
                run: Box::new(run),
                port: Some(switcher::Port {
                    listed: tab.is_some_and(|t| t.ports.contains(&port)),
                    icon,
                    tooltip: format!("{verb} localhost:{port}"),
                    open: Box::new(open),
                }),
            });
        }
        items
    }

    /// With something to look for already.
    fn go_to(self: &Rc<Self>, query: &str) {
        if !self.loaded.get() || self.window.visible_dialog().is_some() {
            return;
        }
        let item = |icon, name: &str, detail: String, kind, run: Box<dyn Fn(&Rc<Self>)>| {
            let covo = Rc::downgrade(self);
            let run = Box::new(move || {
                if let Some(covo) = covo.upgrade() {
                    run(&covo);
                }
            });
            switcher::Item { icon, name: name.to_owned(), detail, kind, run, port: None }
        };
        let mut items = Vec::new();
        let state = self.state.borrow();
        for tab in state.tabs.iter().filter(|t| !t.hidden) {
            let id = tab.id;
            let folder = tab.folder.as_deref().map(shorten).unwrap_or_default();
            let folder = in_project(&state, tab.project, folder);
            let icon = "utilities-terminal-symbolic";
            items.push(item(icon, &tab.name, folder, "Terminal", Box::new(move |covo| {
                covo.show_tab(id)
            })));
        }
        for command in &state.commands {
            let id = command.id;
            // Its terminal is already there.
            if state.tabs.iter().any(|t| t.saved == Some(id) && !t.hidden) {
                continue;
            }
            let line = command.command.lines().next().unwrap_or_default();
            let detail = if line == command.name() { String::new() } else { line.to_owned() };
            let detail = in_project(&state, command.project, detail);
            let icon = "media-playback-start-symbolic";
            items.push(item(icon, command.name(), detail, "Command", Box::new(move |covo| {
                covo.request(Request::Launch { command: id })
            })));
        }
        for project in &state.projects {
            let id = project.id;
            let detail = shorten(&expand(&project.folder));
            items.push(item("folder-symbolic", &project.name, detail, "Project", Box::new(move |covo| {
                covo.show_project(Some(id))
            })));
        }
        for folder in &state.folders {
            let path = folder.clone();
            let name = Path::new(folder).file_name().map(|n| n.to_string_lossy().into_owned());
            let name = name.unwrap_or_else(|| folder.clone());
            let detail = shorten(Path::new(folder));
            items.push(item("folder-symbolic", &name, detail, "Folder", Box::new(move |covo| {
                covo.open_folder(&path)
            })));
        }
        items.extend(self.port_items(&state));
        drop(state);
        let covo = Rc::downgrade(self);
        let looked = "Terminals, commands, projects, :ports";
        switcher::present(&self.window, "Go to", looked, items, query, move || {
            if let Some(covo) = covo.upgrade() {
                covo.focus_terminal();
            }
        });
    }

    // ---- Terminals -------------------------------------------------------

    fn tab(&self, id: u64) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    fn selected(&self) -> Option<Rc<Tab>> {
        self.shown.get().front.and_then(|id| self.tab(id))
    }

    /// Once the click is over: the list takes the focus while handling it.
    fn focus_terminal(&self) {
        let window = self.window.clone();
        let Some(view) = self.selected().map(|t| t.view.clone()) else { return };
        glib::idle_add_local_once(move || {
            if window.visible_dialog().is_none() && view.is_mapped() {
                view.grab_focus();
            }
        });
    }

    fn step(self: &Rc<Self>, by: i32) {
        let tabs = self.listed_tabs();
        if let Some(at) = tabs.iter().position(|t| Some(t.id) == self.shown.get().front) {
            let next = (at as i32 + by).rem_euclid(tabs.len() as i32);
            self.show_tab(tabs[next as usize].id);
        }
    }

    fn in_view(&self, tab: &Tab) -> bool {
        let info = tab.info();
        !info.hidden && info.project == self.project.get()
    }

    /// Go to a terminal, in whatever project.
    fn show_tab(self: &Rc<Self>, id: u64) {
        let Some(tab) = self.tab(id) else { return };
        let project = tab.info().project;
        if self.set_project(project) {
            self.sync_rows();
        }
        self.bring(Some(id));
        self.focus_terminal();
    }

    /// Go to a project, on what was last in view there.
    fn show_project(self: &Rc<Self>, id: Option<u64>) {
        if self.set_project(id) {
            self.sync_rows();
            self.bring(None);
        }
    }

    /// Tells whether it changed.
    fn set_project(&self, id: Option<u64>) -> bool {
        let before = self.project.replace(id);
        if before == id {
            return false;
        }
        let mut recent = self.recent.borrow_mut();
        recent.retain(|p| *p != before && *p != id);
        recent.insert(0, before);
        drop(recent);
        self.shown.set(self.shown_before.borrow().get(&id).copied().unwrap_or_default());
        if let Err(error) = store("project", id.unwrap_or(0)) {
            self.toast(&format!("Could not save the project in view: {error}"));
        }
        true
    }

    /// A new terminal in the folder of the project in view. Outside projects, in the folder of
    /// the terminal in front.
    fn open(self: &Rc<Self>) {
        if !self.loaded.get() {
            self.wants_new.set(true);
            return;
        }
        let project = self.project.get();
        let folder = match self.project_named(project) {
            Some(project) => {
                let folder = expand(&project.folder);
                if !folder.is_dir() {
                    let folder = shorten(&folder);
                    self.toast(&format!("{folder} does not exist: opening the home folder"));
                }
                Some(folder)
            }
            None => self.selected().and_then(|t| t.info().folder.clone()),
        };
        self.request(Request::Open { folder, project, text: None });
    }

    fn add(self: &Rc<Self>, info: &TabInfo) {
        let Some(remote) = self.link.borrow().as_ref().map(|l| l.terminal(info.id)) else { return };
        let view = TermView::new(remote);
        view.set_zoom(font_scale(self.zoom.get()));
        let page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        page.append(&view);
        page.append(&gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(view.adjustment())));
        self.panes.add(&page);

        let dot = sidebar::dot();
        dot.set_margin_start(4);
        let label = gtk::Label::builder()
            .xalign(0.)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let folder = gtk::Label::builder()
            .xalign(0.)
            .ellipsize(pango::EllipsizeMode::Start)
            .css_classes(["caption", "dim-label"])
            .build();
        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.set_hexpand(true);
        text.append(&label);
        text.append(&folder);
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close terminal (Ctrl+W)")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular", "close"])
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.add_css_class("terminal-row");
        content.append(&dot);
        content.append(&text);
        let port = sidebar::port_button();
        content.append(&port);
        content.append(&close);
        let row = gtk::ListBoxRow::builder().child(&content).build();

        let tab = Rc::new(Tab {
            id: info.id,
            info: RefCell::new(info.clone()),
            view,
            page,
            row,
            dot,
            label,
            folder,
            port,
        });

        let covo = Rc::downgrade(self);
        let weak = Rc::downgrade(&tab);
        close.connect_clicked(move |_| {
            if let (Some(covo), Some(tab)) = (covo.upgrade(), weak.upgrade()) {
                covo.ask_close(&tab);
            }
        });
        let click = gtk::GestureClick::new();
        let covo = Rc::downgrade(self);
        let weak = Rc::downgrade(&tab);
        click.connect_released(move |_, count, _, _| {
            if let (Some(covo), Some(tab)) = (covo.upgrade(), weak.upgrade()) {
                if count == 2 {
                    covo.rename(&tab);
                } else if count == 1 {
                    covo.focus_terminal();
                }
            }
        });
        text.add_controller(click);
        let focus = gtk::EventControllerFocus::new();
        let covo = Rc::downgrade(self);
        let id = tab.id;
        focus.connect_enter(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.focused(id);
            }
        });
        tab.view.add_controller(focus);

        self.tabs.borrow_mut().push(tab);
    }

    fn ask_close(self: &Rc<Self>, tab: &Rc<Tab>) {
        let id = tab.id;
        let (name, saved) = (tab.info().name.clone(), tab.info().saved);
        if saved.is_some_and(|c| self.state.borrow().kept.contains(&c)) {
            // Its entry among the saved commands brings it back.
            self.request(Request::Hide { id });
            self.toast(&format!("“{name}” keeps running: find it in Commands"));
            return;
        }
        if self.revision.get() >= 12 && tab.info().used {
            self.discard(tab);
            return;
        }
        if !tab.running() {
            self.request(Request::Close { id });
            return;
        }
        let covo = self.clone();
        self.confirm(
            "Close the terminal?",
            &format!("“{name}” is running and will be stopped."),
            "Close",
            move || covo.request(Request::Close { id }),
        );
    }

    /// Close, leaving some time to undo it.
    fn discard(self: &Rc<Self>, tab: &Rc<Tab>) {
        self.request(Request::Discard { id: tab.id });
        let mut discarded = self.discarded.borrow_mut();
        if let Some((toast, ids)) = &mut *discarded {
            ids.push(tab.id);
            toast.set_title(&format!("{} terminals closed", ids.len()));
            let toast = toast.clone();
            drop(discarded);
            // Starts its time again.
            self.toasts.add_toast(toast);
            return;
        }
        let name = tab.info().name.clone();
        // What matters is at the end of the message.
        let name = match name.char_indices().nth(32) {
            Some((at, _)) => format!("{}…", name[..at].trim_end()),
            None => name,
        };
        let title = match tab.running() {
            true => format!("“{name}” closed, about to be stopped"),
            false => format!("“{name}” closed"),
        };
        let toast = adw::Toast::builder()
            .title(title)
            .use_markup(false)
            .button_label("Undo")
            .timeout(8)
            .priority(adw::ToastPriority::High)
            .build();
        let covo = Rc::downgrade(self);
        toast.connect_button_clicked(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.end_discarded(|id| Request::Recover { id });
            }
        });
        let covo = Rc::downgrade(self);
        toast.connect_dismissed(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.end_discarded(|id| Request::Close { id });
            }
        });
        *discarded = Some((toast.clone(), vec![tab.id]));
        drop(discarded);
        self.toasts.add_toast(toast);
    }

    fn end_discarded(&self, request: fn(u64) -> Request) {
        let discarded = self.discarded.take();
        for id in discarded.into_iter().flat_map(|d| d.1) {
            self.request(request(id));
        }
    }

    fn copy_output(&self, text: &str, cut: bool) {
        if text.is_empty() {
            self.toast("The last command printed nothing");
            return;
        }
        self.window.clipboard().set_text(text);
        self.toast(&match text.lines().count() {
            1 => "Output copied: 1 line".to_owned(),
            n if cut => format!("Output copied: the last {n} lines"),
            n => format!("Output copied: {n} lines"),
        });
    }

    fn ask_stop_all(self: &Rc<Self>) {
        let running = self.tabs.borrow().iter().filter(|t| t.running()).count();
        let covo = self.clone();
        let stop = move || {
            covo.request(Request::Shutdown);
            covo.app.quit();
        };
        let scheduled = !self.state.borrow().next.is_empty();
        let mut body = match running {
            0 if !scheduled => return stop(),
            0 => String::new(),
            1 => "One command is running and will be stopped. ".to_owned(),
            n => format!("{n} commands are running and will be stopped. "),
        };
        if running > 0 && self.state.borrow().reopen {
            body.push_str("Terminals come back when you open Covo again, without their commands running. ");
        }
        if scheduled {
            body.push_str("Scheduled commands will not start until you open Covo or log in again.");
        }
        self.confirm("Stop everything?", body.trim_end(), "Stop everything", stop);
    }

    /// If this terminal is not in view any more in the new state, the closest that still is.
    fn near(&self, tab: &Tab, state: &State) -> Option<u64> {
        let project = self.project.get();
        let here = |t: &&TabInfo| !t.hidden && t.project == project;
        let stays = |id: u64| state.tabs.iter().filter(here).any(|t| t.id == id);
        if stays(tab.id) {
            return None;
        }
        let tabs = self.listed_tabs();
        let at = tabs.iter().position(|t| t.id == tab.id)?;
        let mut near: Vec<_> = tabs[at..].iter().chain(tabs[..at].iter().rev()).collect();
        near.retain(|t| stays(t.id));
        near.first().map(|t| t.id)
    }

    fn none_visible(&self) -> bool {
        self.tabs.borrow().iter().all(|t| t.info().hidden)
    }

    fn confirm(&self, heading: &str, body: &str, verb: &str, run: impl Fn() + 'static) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_responses(&[("cancel", "Cancel"), ("ok", verb)]);
        dialog.set_prefer_wide_layout(true);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.connect_response(Some("ok"), move |_, _| run());
        dialog.present(Some(&self.window));
    }

    fn rename(self: &Rc<Self>, tab: &Rc<Tab>) {
        let entry = gtk::Entry::builder()
            .text(tab.info().name.clone())
            .placeholder_text("Automatic name")
            .width_chars(24)
            .build();
        let popover = gtk::Popover::builder().child(&entry).build();
        popover.set_parent(&tab.row);
        let covo = Rc::downgrade(self);
        let weak = Rc::downgrade(tab);
        let shown = tab.info().name.clone();
        entry.connect_activate(glib::clone!(
            #[weak]
            popover,
            move |entry| {
                if let (Some(covo), Some(tab)) = (covo.upgrade(), weak.upgrade()) {
                    let name = entry.text().trim().to_owned();
                    if name != shown {
                        covo.request(Request::Rename { id: tab.id, name });
                    }
                }
                popover.popdown();
            }
        ));
        let view = tab.view.clone();
        popover.connect_closed(move |popover| {
            // Not while the popover is still handling its own closing: it also
            // gives the focus back to the row.
            let popover = popover.clone();
            let view = view.clone();
            glib::idle_add_local_once(move || {
                popover.unparent();
                view.grab_focus();
            });
        });
        popover.popup();
        entry.grab_focus();
    }

    // ---- Saved commands --------------------------------------------------

    /// What the add button starts from: the command in front, if not saved yet.
    fn suggested_command(&self) -> Command {
        let empty = Command { project: self.project.get(), ..Default::default() };
        let Some(tab) = self.selected() else { return empty };
        let info = tab.info();
        let Some(command) = info.command.clone().filter(|_| info.can_restart) else {
            return empty;
        };
        if info.saved.is_some() || self.state.borrow().commands.iter().any(|c| c.command == command)
        {
            return empty;
        }
        Command {
            label: info.custom_name.clone().unwrap_or_default(),
            folder: info.folder.as_deref().map(shorten).unwrap_or_default(),
            command,
            ..empty
        }
    }

    /// Dialog for a new command (id 0) or an existing one.
    fn edit_command(self: &Rc<Self>, command: Command) {
        let new = command.id == 0;
        let row = |title: &str, text: &str| {
            adw::EntryRow::builder().title(title).text(text).activates_default(true).build()
        };
        let label = row("Name (optional)", &command.label);
        let line = row("Command", &command.command);
        let folder = row("Folder (empty: home)", &command.folder);
        let first = label.clone();
        let group = adw::PreferencesGroup::new();
        group.add(&label);
        group.add(&line);
        group.add(&folder);
        let keep = adw::SwitchRow::builder()
            .title("Keep alive")
            .subtitle("If it stops, Covo starts it again")
            .active(command.keep_alive)
            .build();
        group.add(&keep);
        let at_login = adw::SwitchRow::builder()
            .title("Start at login")
            .subtitle("Even without opening Covo")
            .active(command.at_login)
            .build();
        group.add(&at_login);
        let supported = self.revision.get() >= 4;
        let notify = adw::SwitchRow::builder()
            .title("Notify when done")
            .subtitle(if supported {
                "Failures are always notified"
            } else {
                "To use it, finish the update: Menu > Stop everything and quit"
            })
            .active(command.notify)
            .build();
        // What is kept alive is never done.
        let check_notify = glib::clone!(
            #[weak]
            notify,
            move |keep: &adw::SwitchRow| notify.set_sensitive(supported && !keep.is_active())
        );
        check_notify(&keep);
        keep.connect_active_notify(check_notify);
        group.add(&notify);
        let supported = self.revision.get() >= 10;
        let with_project = adw::SwitchRow::builder()
            .title("Start with the project")
            .subtitle(if supported {
                "All at once, from ▶ in Commands"
            } else {
                "To use it, finish the update: Menu > Stop everything and quit"
            })
            .active(command.with_project)
            .sensitive(supported)
            .build();
        group.add(&with_project);
        let automatic = Rc::new(Automatic::new(command.schedule.clone(), self.revision.get()));
        automatic.rows().for_each(|row| group.add(row));
        // What is kept alive runs all the time.
        automatic.set_available(!keep.is_active());
        keep.connect_active_notify(glib::clone!(
            #[strong]
            automatic,
            move |keep| automatic.set_available(!keep.is_active())
        ));

        let heading = if new { "Save a command" } else { "Edit command" };
        let dialog = adw::AlertDialog::new(Some(heading), None);
        dialog.set_extra_child(Some(&group));
        dialog.set_prefer_wide_layout(true);
        dialog.add_response("cancel", "Cancel");
        if !new {
            dialog.add_response("delete", "Delete");
            dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        }
        dialog.add_response("save", "Save");
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");

        let check = glib::clone!(
            #[weak]
            dialog,
            #[weak]
            line,
            #[weak]
            folder,
            #[strong]
            automatic,
            move || {
                let exists = expand(&folder.text()).is_dir();
                if exists {
                    folder.remove_css_class("error");
                } else {
                    folder.add_css_class("error");
                }
                dialog.set_response_enabled(
                    "save",
                    exists && !line.text().trim().is_empty() && automatic.is_valid(),
                );
            }
        );
        check();
        line.connect_changed(glib::clone!(
            #[strong]
            check,
            move |_| check()
        ));
        automatic.connect_changed(check.clone());
        folder.connect_changed(move |_| check());

        let covo = self.clone();
        dialog.connect_response(None, move |_, response| {
            match response {
                "save" => covo.request(Request::PutCommand {
                    command: Command {
                        id: command.id,
                        label: label.text().trim().to_owned(),
                        command: line.text().trim().to_owned(),
                        folder: folder.text().trim().to_owned(),
                        keep_alive: keep.is_active(),
                        at_login: at_login.is_active(),
                        notify: notify.is_active(),
                        with_project: with_project.is_active(),
                        schedule: automatic.schedule(),
                        project: command.project,
                    },
                }),
                "delete" => covo.request(Request::RemoveCommand { command: command.id }),
                _ => (),
            }
        });
        dialog.present(Some(&self.window));
        dialog.set_focus(Some(&first));
    }

    // ---- Folders ---------------------------------------------------

    /// A new terminal in this folder and in the project it belongs to, whatever is in view.
    fn open_in(self: &Rc<Self>, folder: PathBuf) {
        if !self.loaded.get() {
            self.wants_folder.replace(Some(folder));
            return;
        }
        let project = project_of(&self.state.borrow().projects, &folder);
        self.request(Request::Open { folder: Some(folder), project, text: None });
    }

    fn open_folder(self: &Rc<Self>, folder: &str) {
        let path = PathBuf::from(folder);
        if path.is_dir() {
            let project = self.project.get();
            self.request(Request::Open { folder: Some(path), project, text: None });
            return;
        }
        self.toast(&format!("{} does not exist", shorten(&path)));
    }

    fn fill_folders(&self) {
        self.folders.remove_all();
        let add = |menu: &gio::Menu, label: &str, folder: &str| {
            // An underscore would mark a keyboard shortcut.
            let item = gio::MenuItem::new(Some(&label.replace('_', "__")), None);
            item.set_action_and_target_value(Some("win.open-folder"), Some(&folder.to_variant()));
            menu.append_item(&item);
        };
        let new = gio::Menu::new();
        new.append(Some("New command…"), Some("win.add-command"));
        new.append(Some("New project…"), Some("win.add-project"));
        self.folders.append_section(None, &new);
        let home = gio::Menu::new();
        add(&home, "Terminal in Home", &covo_core::saved::home().to_string_lossy());
        self.folders.append_section(None, &home);
        let list = gio::Menu::new();
        for folder in &self.state.borrow().folders {
            add(&list, &shorten(folder.as_ref()), folder);
        }
        if list.n_items() > 0 {
            self.folders.append_section(Some("Saved folders"), &list);
        }
    }

    fn update_star(&self, folder: Option<&Path>) {
        let project = folder.and_then(|f| self.starred(f));
        let icon = if project.is_some() { "starred-symbolic" } else { "non-starred-symbolic" };
        self.star.set_icon_name(icon);
        self.star.set_sensitive(folder.is_some());
        self.star.set_tooltip_text(Some(&match project {
            Some(project) => format!("Edit project {}", project.name),
            None => {
                format!("Make a project of {}", folder.map(shorten).unwrap_or_default())
            }
        }));
    }

    fn toast(&self, text: &str) {
        let toast = adw::Toast::builder().title(text).use_markup(false).timeout(8).build();
        self.toasts.add_toast(toast);
    }

    // ---- Appearance ------------------------------------------------------

    fn update(&self, tab: &Rc<Tab>) {
        let info = tab.info();
        tab.label.set_text(&info.name);
        tab.folder.set_text(&info.folder.as_deref().map(shorten).unwrap_or_default());
        let state = match info.status {
            Status::Idle if info.outcome.is_some() => sidebar::describe(info.outcome.as_ref()),
            Status::Idle => "Idle".to_owned(),
            Status::Running => match &info.asking {
                Some(question) => format!("Waiting for you\n{question}"),
                None if info.outcome.is_some() => sidebar::describe(info.outcome.as_ref()),
                None => "Running".to_owned(),
            },
            Status::Waiting => "Stopped, restarting soon".to_owned(),
            Status::Failed(status) => format!("Failed (code {status})"),
        };
        tab.view.set_folders(self.folders_of(&info));
        sidebar::set_ports(&tab.port, &info.ports);
        sidebar::set_state(&tab.dot, Some(sidebar::Health::of(&info)));
        tab.row.set_tooltip_text(Some(&format!("{}\n{state}", info.name)));
        if self.shown.get().front == Some(tab.id) {
            self.update_header(tab);
        }
    }

    /// Where the files named in a terminal are. Nowhere, if it shows another computer.
    fn folders_of(&self, info: &TabInfo) -> Vec<PathBuf> {
        let first = info.command.as_deref().and_then(|c| c.split_whitespace().next());
        if info.status == Status::Running && matches!(first, Some("ssh" | "mosh")) {
            return Vec::new();
        }
        let project = self.project_named(info.project).map(|p| expand(&p.folder));
        info.folder.clone().into_iter().chain(project).collect()
    }

    fn update_header(&self, tab: &Rc<Tab>) {
        let info = tab.info();
        self.title.set_title(&info.name);
        self.title.set_subtitle(&tab.folder.text());
        self.stop.set_sensitive(matches!(info.status, Status::Running | Status::Waiting));
        self.update_star(info.folder.as_deref());
        self.stop.set_tooltip_text(Some(match info.stops {
            0 => "Stop",
            1 => "Still running? Press again to insist",
            _ => "Force it to stop",
        }));
        let command = info.command.as_ref().filter(|_| info.can_restart);
        self.restart.set_sensitive(command.is_some());
        self.restart.set_tooltip_text(Some(&match command {
            Some(command) => format!("Run “{}” again", command.lines().next().unwrap_or_default()),
            None => "No command to run again".into(),
        }));
    }

    fn show_selected(&self) {
        self.mark_current();
        if self.finding.get().is_some_and(|id| self.selected().is_none_or(|t| t.id != id)) {
            self.find_bar.set_search_mode(false);
        }
        self.arrange();
        if let Some(other) = self.other() {
            // Before the one in front, as the daemon remembers the last.
            self.request(Request::Watch { id: other.id });
            self.app.withdraw_notification(&other.id.to_string());
        }
        match self.selected() {
            Some(tab) => {
                self.update_header(&tab);
                self.request(Request::Watch { id: tab.id });
                self.app.withdraw_notification(&tab.id.to_string());
                // A command starting again must not take the keyboard from a dialog.
                if self.window.visible_dialog().is_none() {
                    tab.view.grab_focus();
                    self.focus_terminal();
                }
                self.tell_seen();
            }
            None => {
                let project = self.project_named(self.project.get());
                self.title.set_title(&project.map_or_else(|| "Covo".to_owned(), |p| p.name));
                self.title.set_subtitle("");
                self.stop.set_sensitive(false);
                self.restart.set_sensitive(false);
                self.update_star(None);
            }
        }
    }
}

/// For search results: where they are, then the rest.
fn in_project(state: &State, project: Option<u64>, detail: String) -> String {
    match state.projects.iter().find(|p| Some(p.id) == project) {
        Some(project) if detail.is_empty() => project.name.clone(),
        Some(project) => format!("{} · {detail}", project.name),
        None => detail,
    }
}

fn clamp_zoom(zoom: i32) -> i32 {
    zoom.clamp(-6, 12)
}

fn font_scale(zoom: i32) -> f64 {
    1.1f64.powi(zoom)
}

/// Apart from what the daemon keeps, as only the window cares.
fn file(name: &str) -> PathBuf {
    glib::user_data_dir().join("covo").join(name)
}

fn load<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::fs::read_to_string(file(name)).ok()?.trim().parse().ok()
}

fn store(name: &str, value: impl ToString) -> std::io::Result<()> {
    let file = file(name);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, value.to_string())
}

fn load_zoom() -> i32 {
    clamp_zoom(load("zoom").unwrap_or(0))
}

/// The project last in view; zero stands for no project.
fn load_project() -> Option<Option<u64>> {
    load::<u64>("project").map(|id| Some(id).filter(|id| *id != 0))
}
