//! The only window: terminals on the left, the selected one on the right.
//! It shows what the daemon says and passes on what the user asks.

use std::cell::{Cell, Ref, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use covo_core::proto::{PROTOCOL, Reply, Request, State, Status, TabInfo};
use covo_core::saved::{Command, expand, shorten};
use gtk::{gio, glib, pango};

use crate::remote::{Link, News};
use crate::summon::summon;
use crate::view::TermView;

struct Tab {
    id: u64,
    info: RefCell<TabInfo>,
    view: TermView,
    page: gtk::Box,
    row: gtk::ListBoxRow,
    dot: gtk::Box,
    label: gtk::Label,
    folder: gtk::Label,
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
    list: gtk::ListBox,
    commands: gtk::ListBox,
    folders: gio::Menu,
    star: gtk::Button,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    title: adw::WindowTitle,
    restart: gtk::Button,
    stop: gtk::Button,
    tabs: RefCell<Vec<Rc<Tab>>>,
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
    /// The user agreed to end the old daemon.
    restarting: Cell<bool>,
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

        let list = gtk::ListBox::new();
        list.add_css_class("navigation-sidebar");
        list.set_selection_mode(gtk::SelectionMode::Browse);

        let folders = gio::Menu::new();
        let add = adw::SplitButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("New terminal (Ctrl+Shift+T)")
            .dropdown_tooltip("Open in a folder")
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
        menu.append_submenu(Some("Close unused terminals"), &unused);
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
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        let commands = gtk::ListBox::new();
        commands.add_css_class("navigation-sidebar");
        commands.set_selection_mode(gtk::SelectionMode::None);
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
        heading.add_css_class("heading");
        let add_command = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Save a command")
            .action_name("win.add-command")
            .css_classes(["flat"])
            .build();
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.set_margin_start(14);
        bar.set_margin_end(6);
        bar.set_margin_top(4);
        bar.append(&heading);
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
        sidebar.set_content(Some(&side));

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

        let stack = gtk::Stack::new();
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
        stack.add_named(&empty, Some("empty"));
        let content = adw::ToolbarView::new();
        content.add_top_bar(&header);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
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
            list,
            commands,
            folders,
            star,
            toasts,
            stack,
            title,
            restart,
            stop,
            tabs: RefCell::default(),
            state: RefCell::default(),
            link: RefCell::default(),
            connected: Cell::new(Instant::now()),
            revision: Cell::default(),
            loaded: Cell::new(false),
            wants_new: Cell::new(false),
            restarting: Cell::new(false),
        });
        covo.setup();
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
        action("toggle-folder", &[], |c| c.toggle_folder());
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
        self.commands.connect_row_activated(move |_, row| {
            let Some(covo) = covo.upgrade() else { return };
            let command = covo.state.borrow().commands.get(row.index() as usize).map(|c| c.id);
            if let Some(command) = command {
                covo.request(Request::Launch { command });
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

        // "covo --new-tab", meant for a desktop shortcut.
        let new_tab = gio::SimpleAction::new("new-tab", None);
        let covo = self.clone();
        new_tab.connect_activate(move |_, _| {
            covo.open();
            summon(&covo.window);
        });
        self.app.add_action(&new_tab);

        // Clicking a notification.
        let show = gio::SimpleAction::new("show", Some(glib::VariantTy::UINT64));
        let covo = self.clone();
        show.connect_activate(move |_, id| {
            let id = id.and_then(|id| id.get::<u64>());
            if let Some(tab) = id.and_then(|id| covo.tab(id)) {
                covo.list.select_row(Some(&tab.row));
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

        // Sorting, unlike taking rows out and back in, keeps the selection.
        let covo = Rc::downgrade(self);
        self.list.set_sort_func(move |a, b| {
            let Some(covo) = covo.upgrade() else { return gtk::Ordering::Equal };
            let tabs = covo.tabs.borrow();
            let place = |row: &gtk::ListBoxRow| tabs.iter().position(|t| t.row == *row);
            place(a).cmp(&place(b)).into()
        });
        self.make_sortable(&self.list, |covo, from, before| {
            let tabs = covo.tabs.borrow();
            let id = |row: &gtk::ListBoxRow| tabs.iter().find(|t| t.row == *row).map(|t| t.id);
            let before = before.and_then(id);
            Some(Request::MoveTab { id: id(from)?, before })
        });
        self.make_sortable(&self.commands, |covo, from, before| {
            let state = covo.state.borrow();
            let id = |row: &gtk::ListBoxRow| state.commands.get(row.index() as usize).map(|c| c.id);
            let before = before.and_then(id);
            Some(Request::MoveCommand { command: id(from)?, before })
        });
        let covo = self.clone();
        self.list.connect_row_selected(move |_, _| covo.show_selected());
        let covo = self.clone();
        self.window.connect_is_active_notify(move |_| {
            if let Some(tab) = covo.selected().filter(|_| covo.window.is_active()) {
                covo.app.withdraw_notification(&tab.id.to_string());
            }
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
        if self.restarting.replace(false) {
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
                }
            }
            News::Clipboard(text) => self.window.clipboard().set_text(&text),
            News::Reply(Reply::Hello { protocol, .. }) if protocol != PROTOCOL => {
                self.ask_update()
            }
            News::Reply(Reply::Hello { revision, .. }) => self.revision.set(revision),
            News::Reply(Reply::State(state)) => {
                self.apply(state);
                if !self.loaded.replace(true)
                    && (self.wants_new.replace(false) || self.none_visible())
                {
                    self.open();
                }
            }
            News::Reply(Reply::Select { id }) => {
                if let Some(tab) = self.tab(id) {
                    self.list.select_row(Some(&tab.row));
                    self.focus_terminal();
                }
            }
            News::Reply(Reply::Notice { title, body, tab }) => self.notice(&title, &body, tab),
            News::Reply(Reply::Problem { text }) => self.toast(&text),
            News::Reply(_) | News::Lost => (),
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
                covo.restarting.set(true);
                covo.request(Request::Shutdown);
            } else {
                covo.app.quit();
            }
        });
        dialog.present(Some(&self.window));
    }

    fn notice(&self, title: &str, body: &str, tab: Option<u64>) {
        let active = self.window.is_active();
        if active && tab.is_some() && self.selected().map(|t| t.id) == tab {
            return;
        }
        if active && tab.is_none() {
            self.toast(&format!("{title}: {}", body.lines().last().unwrap_or_default()));
            return;
        }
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

        let gone: Vec<_> = {
            let tabs = self.tabs.borrow();
            tabs.iter().filter(|t| !state.tabs.iter().any(|i| i.id == t.id)).cloned().collect()
        };
        for info in &state.tabs {
            match self.tab(info.id) {
                Some(tab) => {
                    tab.info.replace(info.clone());
                }
                None => self.add(info),
            }
        }
        for tab in gone {
            self.tabs.borrow_mut().retain(|t| t.id != tab.id);
            self.app.withdraw_notification(&tab.id.to_string());
            let (index, selected) = (tab.row.index(), tab.row.is_selected());
            self.list.remove(&tab.row);
            self.stack.remove(&tab.page);
            if let Some(link) = &*self.link.borrow() {
                link.forget(tab.id);
            }
            if selected {
                self.select_near(index);
            }
        }
        let order = |tabs: &[Rc<Tab>]| tabs.iter().map(|t| t.id).collect::<Vec<_>>();
        let before = order(&self.tabs.borrow());
        let place = |t: &Rc<Tab>| state.tabs.iter().position(|i| i.id == t.id);
        self.tabs.borrow_mut().sort_by_key(place);
        if order(&self.tabs.borrow()) != before {
            self.list.invalidate_sort();
        }
        let tabs = self.tabs.borrow().clone();
        for tab in &tabs {
            let hidden = tab.info().hidden;
            tab.row.set_visible(!hidden);
            if hidden && tab.row.is_selected() {
                self.select_near(tab.row.index());
            }
            self.update(tab);
        }
        if self.list.selected_row().is_none() {
            let last = state.selected.and_then(|id| self.tab(id));
            match last.filter(|t| t.row.is_visible()) {
                Some(tab) => self.list.select_row(Some(&tab.row)),
                None => self.select_near(0),
            }
        }

        let runs = |s: &State| -> Vec<_> {
            s.tabs.iter().filter(|t| t.saved.is_some()).map(|t| (t.saved, t.status)).collect()
        };
        if old.commands != state.commands
            || old.kept != state.kept
            || old.failures != state.failures
            || runs(&old) != runs(&state)
        {
            self.fill_commands();
        }
        let action = self.app.lookup_action("close-unused");
        if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
            action.set_enabled(self.revision.get() >= 2);
            action.set_state(&(state.close_unused_secs as i32).to_variant());
        }
        if old.folders != state.folders || self.folders.n_items() == 0 {
            self.fill_folders();
            if let Some(tab) = self.selected() {
                self.update_header(&tab);
            }
        }
    }

    /// Let rows be dragged to another place in their list. `request` gets the row and the
    /// one it must come before, if any.
    fn make_sortable(
        self: &Rc<Self>,
        list: &gtk::ListBox,
        request: fn(&Self, &gtk::ListBoxRow, Option<&gtk::ListBoxRow>) -> Option<Request>,
    ) {
        list.add_css_class("sortable");
        // Both sit on the list, as its rows may be replaced meanwhile.
        let dragged: Rc<Cell<Option<i32>>> = Rc::default();
        let source = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
        source.connect_prepare(glib::clone!(
            #[strong]
            dragged,
            #[weak]
            list,
            #[upgrade_or]
            None,
            move |source, x, y| {
                let row = list.row_at_y(y as i32)?;
                let at = list.compute_point(&row, &gtk::graphene::Point::new(x as f32, y as f32))?;
                let image = gtk::WidgetPaintable::new(Some(&row)).current_image();
                source.set_icon(Some(&image), at.x() as i32, at.y() as i32);
                dragged.set(Some(row.index()));
                Some(gtk::gdk::ContentProvider::for_value(&row.index().to_value()))
            }
        ));
        let covo = Rc::downgrade(self);
        source.connect_drag_end(glib::clone!(
            #[strong]
            dragged,
            #[weak]
            list,
            move |_, _, _| {
                dragged.set(None);
                mark_drop(&list, None);
                if let Some(covo) = covo.upgrade() {
                    covo.focus_terminal();
                }
            }
        ));
        list.add_controller(source);

        let target = gtk::DropTarget::new(glib::Type::I32, gtk::gdk::DragAction::MOVE);
        target.connect_accept(glib::clone!(
            #[strong]
            dragged,
            move |_, _| dragged.get().is_some()
        ));
        target.connect_motion(glib::clone!(
            #[weak]
            list,
            #[upgrade_or]
            gtk::gdk::DragAction::empty(),
            move |_, _, y| {
                mark_drop(&list, Some(y));
                gtk::gdk::DragAction::MOVE
            }
        ));
        target.connect_leave(glib::clone!(
            #[weak]
            list,
            move |_| mark_drop(&list, None)
        ));
        let covo = Rc::downgrade(self);
        target.connect_drop(glib::clone!(
            #[weak]
            list,
            #[upgrade_or]
            false,
            move |_, _, _, y| {
                let row = dragged.get().and_then(|i| list.row_at_index(i));
                let (Some(covo), Some(row)) = (covo.upgrade(), row) else { return false };
                let before = row_after(&list, y);
                if before.as_ref() == Some(&row) {
                    return true;
                }
                if covo.revision.get() < 1 {
                    covo.toast("To reorder, finish the update: Menu > Stop everything and quit");
                    return false;
                }
                let request = request(&covo, &row, before.as_ref());
                if let Some(request) = request {
                    covo.request(request);
                }
                true
            }
        ));
        list.add_controller(target);
    }

    // ---- Terminals -------------------------------------------------------

    fn tab(&self, id: u64) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    fn selected(&self) -> Option<Rc<Tab>> {
        let row = self.list.selected_row()?;
        self.tabs.borrow().iter().find(|t| t.row == row).cloned()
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

    fn step(&self, by: i32) {
        let rows: Vec<_> = (0..)
            .map_while(|i| self.list.row_at_index(i))
            .filter(|r| r.is_visible())
            .collect();
        let selected = self.list.selected_row();
        if let Some(at) = rows.iter().position(|r| Some(r) == selected.as_ref()) {
            let next = (at as i32 + by).rem_euclid(rows.len() as i32);
            self.list.select_row(Some(&rows[next as usize]));
        }
    }

    /// A new terminal in the folder of the one in front.
    fn open(self: &Rc<Self>) {
        if !self.loaded.get() {
            self.wants_new.set(true);
            return;
        }
        let folder = self.selected().and_then(|t| t.info().folder.clone());
        self.request(Request::Open { folder });
    }

    fn add(self: &Rc<Self>, info: &TabInfo) {
        let Some(remote) = self.link.borrow().as_ref().map(|l| l.terminal(info.id)) else { return };
        let view = TermView::new(remote);
        let page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        page.append(&view);
        page.append(&gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(view.adjustment())));
        self.stack.add_child(&page);

        let dot = gtk::Box::builder()
            .css_classes(["state"])
            .valign(gtk::Align::Center)
            .margin_start(4)
            .build();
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

        self.tabs.borrow_mut().push(tab.clone());
        self.list.append(&tab.row);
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

    fn ask_stop_all(self: &Rc<Self>) {
        let running = self.tabs.borrow().iter().filter(|t| t.running()).count();
        let covo = self.clone();
        let stop = move || {
            covo.request(Request::Shutdown);
            covo.app.quit();
        };
        let body = match running {
            0 => return stop(),
            1 => "One command is running and will be stopped.".into(),
            n => format!("{n} commands are running and will be stopped."),
        };
        self.confirm("Stop everything?", &body, "Stop everything", stop);
    }

    /// Select the first visible terminal from this place on, or else the last before it.
    fn select_near(self: &Rc<Self>, index: i32) {
        let rows: Vec<_> = (0..).map_while(|i| self.list.row_at_index(i)).collect();
        let (before, after) = rows.split_at((index.max(0) as usize).min(rows.len()));
        let next = after
            .iter()
            .find(|r| r.is_visible())
            .or_else(|| before.iter().rev().find(|r| r.is_visible()));
        self.list.select_row(next);
        self.show_selected();
    }

    fn none_visible(&self) -> bool {
        !self.tabs.borrow().iter().any(|t| t.row.is_visible())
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

    fn fill_commands(self: &Rc<Self>) {
        // Not remove_all, which also drops the hint for the empty list.
        while let Some(row) = self.commands.row_at_index(0) {
            self.commands.remove(&row);
        }
        let state = self.state.borrow();
        for command in &state.commands {
            let status = state.tabs.iter().find(|t| t.saved == Some(command.id)).map(|t| t.status);
            let waiting = status == Some(Status::Waiting);
            let running = status.is_some() && !waiting;
            let kept = state.kept.contains(&command.id);
            let failure = state.failures.iter().find(|f| f.0 == command.id).map(|f| f.1.clone());
            let icon = gtk::Image::from_icon_name("media-playback-start-symbolic");
            icon.set_margin_start(2);
            icon.add_css_class(match (running, &failure) {
                _ if waiting => "warning",
                (true, _) => "success",
                (_, Some(_)) => "error",
                _ => "dim-label",
            });
            let label = gtk::Label::builder()
                .label(command.name())
                .xalign(0.)
                .hexpand(true)
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text("Edit or delete")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular", "close"])
                .build();
            let covo = Rc::downgrade(self);
            let id = command.id;
            edit.connect_clicked(move |_| {
                let Some(covo) = covo.upgrade() else { return };
                let command = covo.state.borrow().commands.iter().find(|c| c.id == id).cloned();
                if let Some(command) = command {
                    covo.edit_command(command);
                }
            });
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            content.add_css_class("terminal-row");
            content.append(&icon);
            content.append(&label);
            content.append(&edit);
            if command.keep_alive && (kept || running) {
                let (icon, tooltip) = if kept {
                    ("media-playback-pause-symbolic", "Pause keep alive: if it stops, it stays stopped")
                } else {
                    ("media-playlist-repeat-symbolic", "Resume keep alive")
                };
                let keep = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(tooltip)
                    .valign(gtk::Align::Center)
                    .css_classes(["flat", "circular", "keep"])
                    .build();
                let covo = Rc::downgrade(self);
                keep.connect_clicked(move |_| {
                    if let Some(covo) = covo.upgrade() {
                        covo.request(Request::Keep { command: id, on: !kept });
                    }
                });
                content.append(&keep);
            }
            let state = match (running, failure) {
                (_, reason) if waiting => {
                    format!("Stopped, restarting soon\n{}", reason.unwrap_or_default())
                }
                (true, _) if kept => "Running, keep alive on".to_owned(),
                (true, _) if command.keep_alive => "Running, keep alive paused".to_owned(),
                (true, _) => "Running: click to view it".to_owned(),
                (_, Some(reason)) => format!("Failed:\n{reason}"),
                _ => "Click to start it".to_owned(),
            };
            let row = gtk::ListBoxRow::builder()
                .child(&content)
                .tooltip_text(format!("{}\n{state}", command.command).trim_end())
                .build();
            self.commands.append(&row);
        }
    }

    /// What the add button starts from: the command in front, if not saved yet.
    fn suggested_command(&self) -> Command {
        let Some(tab) = self.selected() else { return Command::default() };
        let info = tab.info();
        let Some(command) = info.command.clone().filter(|_| info.can_restart) else {
            return Command::default();
        };
        if info.saved.is_some() || self.state.borrow().commands.iter().any(|c| c.command == command)
        {
            return Command::default();
        }
        Command {
            label: info.custom_name.clone().unwrap_or_default(),
            folder: info.folder.as_deref().map(shorten).unwrap_or_default(),
            command,
            ..Default::default()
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
            .subtitle("Starts when you log in, without opening Covo")
            .active(command.at_login)
            .build();
        group.add(&at_login);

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
            move || {
                let exists = expand(&folder.text()).is_dir();
                if exists {
                    folder.remove_css_class("error");
                } else {
                    folder.add_css_class("error");
                }
                dialog.set_response_enabled("save", exists && !line.text().trim().is_empty());
            }
        );
        check();
        line.connect_changed(glib::clone!(
            #[strong]
            check,
            move |_| check()
        ));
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
                    },
                }),
                "delete" => covo.request(Request::RemoveCommand { command: command.id }),
                _ => (),
            }
        });
        dialog.present(Some(&self.window));
        dialog.set_focus(Some(&first));
    }

    // ---- Saved folders ---------------------------------------------------

    fn open_folder(self: &Rc<Self>, folder: &str) {
        let path = PathBuf::from(folder);
        if path.is_dir() {
            self.request(Request::Open { folder: Some(path) });
            return;
        }
        let covo = self.clone();
        let saved = folder.to_owned();
        self.confirm(
            "The folder no longer exists",
            &format!("Remove {} from the saved ones?", shorten(&path)),
            "Remove",
            move || {
                if covo.state.borrow().folders.contains(&saved) {
                    covo.request(Request::ToggleFolder { folder: saved.clone() });
                }
            },
        );
    }

    fn toggle_folder(&self) {
        let Some(tab) = self.selected() else { return };
        if let Some(folder) = tab.info().folder.as_ref().and_then(|d| d.to_str()) {
            self.request(Request::ToggleFolder { folder: folder.to_owned() });
        }
        tab.view.grab_focus();
    }

    fn fill_folders(&self) {
        self.folders.remove_all();
        let add = |menu: &gio::Menu, label: &str, folder: &str| {
            // An underscore would mark a keyboard shortcut.
            let item = gio::MenuItem::new(Some(&label.replace('_', "__")), None);
            item.set_action_and_target_value(Some("win.open-folder"), Some(&folder.to_variant()));
            menu.append_item(&item);
        };
        let home = gio::Menu::new();
        add(&home, "Home", &covo_core::saved::home().to_string_lossy());
        self.folders.append_section(None, &home);
        let list = gio::Menu::new();
        for folder in &self.state.borrow().folders {
            add(&list, &shorten(folder.as_ref()), folder);
        }
        if list.n_items() == 0 {
            // No such action, so it shows as disabled.
            list.append(Some("Use the star to save a folder"), Some("win.none"));
        }
        self.folders.append_section(Some("Saved folders"), &list);
    }

    fn update_star(&self, folder: Option<&Path>) {
        let saved = folder
            .and_then(|d| d.to_str())
            .is_some_and(|d| self.state.borrow().folders.iter().any(|f| f == d));
        self.star.set_icon_name(if saved { "starred-symbolic" } else { "non-starred-symbolic" });
        self.star.set_sensitive(folder.is_some());
        let folder = folder.map(shorten).unwrap_or_default();
        self.star.set_tooltip_text(Some(&if saved {
            format!("Remove {folder} from saved folders")
        } else {
            format!("Save folder {folder}")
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
        let (class, state) = match info.status {
            Status::Idle => (None, "Idle".to_owned()),
            Status::Running => (Some("running"), "Running".to_owned()),
            Status::Waiting => (Some("waiting"), "Stopped, restarting soon".to_owned()),
            Status::Failed(status) => (Some("failed"), format!("Failed (code {status})")),
        };
        for name in ["running", "waiting", "failed"] {
            if class == Some(name) {
                tab.dot.add_css_class(name);
            } else {
                tab.dot.remove_css_class(name);
            }
        }
        tab.row.set_tooltip_text(Some(&format!("{}\n{state}", info.name)));
        if tab.row.is_selected() {
            self.update_header(tab);
        }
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
        match self.selected() {
            Some(tab) => {
                self.stack.set_visible_child(&tab.page);
                self.update_header(&tab);
                self.request(Request::Watch { id: tab.id });
                self.app.withdraw_notification(&tab.id.to_string());
                // A command starting again must not take the keyboard from a dialog.
                if self.window.visible_dialog().is_none() {
                    tab.view.grab_focus();
                    self.focus_terminal();
                }
            }
            None if self.none_visible() => {
                self.stack.set_visible_child_name("empty");
                self.title.set_title("Covo");
                self.title.set_subtitle("");
                self.stop.set_sensitive(false);
                self.restart.set_sensitive(false);
                self.update_star(None);
            }
            None => (),
        }
    }
}

/// The visible row that something dropped at this height goes before.
fn row_after(list: &gtk::ListBox, y: f64) -> Option<gtk::ListBoxRow> {
    (0..).map_while(|i| list.row_at_index(i)).filter(|r| r.is_visible()).find(|row| {
        row.compute_bounds(list).is_some_and(|b| y < f64::from(b.y() + b.height() / 2.))
    })
}

/// Draw a line where the dragged row would go.
fn mark_drop(list: &gtk::ListBox, y: Option<f64>) {
    let rows: Vec<_> =
        (0..).map_while(|i| list.row_at_index(i)).filter(|r| r.is_visible()).collect();
    for row in &rows {
        row.remove_css_class("drop-before");
        row.remove_css_class("drop-after");
    }
    let Some(y) = y else { return };
    match row_after(list, y) {
        Some(row) => row.add_css_class("drop-before"),
        None => rows.iter().last().into_iter().for_each(|r| r.add_css_class("drop-after")),
    }
}
