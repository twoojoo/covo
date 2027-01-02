//! The sidebar shows one project at a time: a selector above, then its terminals, then its
//! saved commands.

use std::mem::discriminant;

use covo_core::ports::{self, is_web};

use super::*;

/// What a row stands for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Entry {
    /// In the selector. Without a number, what is in no project.
    Project(Option<u64>),
    Tab(u64),
    Command(u64),
}

/// All that is drawn in a row: it is made again only when this changes.
#[derive(Clone, Debug, PartialEq)]
enum Look {
    /// Kept up to date by `Covo::update`.
    Tab,
    Project(ProjectLook),
    Command(CommandLook),
}

/// A project in short.
#[derive(Clone, Debug, PartialEq)]
struct ProjectLook {
    name: String,
    /// The worst state inside, if anything is open or failed.
    worst: Option<Health>,
    open: usize,
    problem: Option<String>,
    details: String,
}

/// From best to worst.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub(super) enum Health {
    Idle,
    Running,
    Waiting,
    /// Its program goes on, but finished what it was doing.
    Done,
    /// It waits for the user.
    Asking,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
struct CommandLook {
    command: Command,
    status: Option<Status>,
    /// By the user.
    stopped: bool,
    asking: Option<String>,
    outcome: Option<Outcome>,
    next: Option<i64>,
    kept: bool,
    failure: Option<String>,
    ports: Vec<u16>,
}

pub(super) struct Row {
    row: gtk::ListBoxRow,
    entry: Entry,
    look: Look,
}

/// Where something dragged would go, and how to show it.
struct Place {
    before: Option<u64>,
    mark: (gtk::ListBoxRow, &'static str),
}

/// The button that tells the project in view and opens the list of them all.
pub(super) struct Selector {
    pub button: gtk::MenuButton,
    pub list: gtk::ListBox,
    name: gtk::Label,
    /// Shown when something is wrong in another project.
    dot: gtk::Box,
    edit: gtk::Button,
}

impl Selector {
    pub(super) fn new() -> Self {
        let list = new_list();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(420)
            .width_request(230)
            .child(&list)
            .build();
        let popover = gtk::Popover::builder().css_classes(["menu", "projects"]).build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&scroller);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let choice = |label: &str, action: &str| {
            let text = gtk::Label::builder().label(label).xalign(0.).build();
            let button = gtk::Button::builder()
                .child(&text)
                .action_name(action)
                .css_classes(["flat", "choice"])
                .build();
            button.connect_clicked(glib::clone!(
                #[weak]
                popover,
                move |_| popover.popdown()
            ));
            content.append(&button);
            button
        };
        choice("New project…", "win.add-project");
        let edit = choice("Edit project…", "win.edit-project");
        popover.set_child(Some(&content));

        let name = gtk::Label::builder()
            .xalign(0.)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let dot = dot();
        let child = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        child.append(&name);
        child.append(&dot);
        let button = gtk::MenuButton::builder()
            .child(&child)
            .always_show_arrow(true)
            .popover(&popover)
            .margin_start(6)
            .margin_end(6)
            .margin_bottom(4)
            .visible(false)
            .css_classes(["selector"])
            .build();
        Self { button, list, name, dot, edit }
    }
}

/// Starts and stops the commands that go with the project in view.
pub(super) struct Together {
    pub start: gtk::Button,
    pub stop: gtk::Button,
}

impl Together {
    pub(super) fn new() -> Self {
        let button = |icon: &str, action: &str| {
            gtk::Button::builder()
                .icon_name(icon)
                .action_name(action)
                .visible(false)
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular", "small"])
                .build()
        };
        Self {
            start: button("media-playback-start-symbolic", "win.start-project"),
            stop: button("media-playback-stop-symbolic", "win.stop-project"),
        }
    }

    fn update(&self, state: &State, project: Option<u64>) {
        let names = |open: bool| -> Vec<_> {
            state.together(project).filter(|c| c.1 == open).map(|c| c.0.name()).collect()
        };
        for (button, verb, names) in
            [(&self.start, "Start", names(false)), (&self.stop, "Stop", names(true))]
        {
            button.set_visible(!names.is_empty());
            button.set_tooltip_text(Some(&format!("{verb} with the project:\n{}", names.join("\n"))));
        }
    }
}

/// Tells the first port that a program listens on, and opens it.
pub(super) fn port_button() -> gtk::Button {
    gtk::Button::builder()
        .action_name("win.open-port")
        .action_target(&0u64.to_variant())
        .valign(gtk::Align::Center)
        .visible(false)
        .css_classes(["flat", "port", "caption", "numeric"])
        .build()
}

pub(super) fn set_ports(button: &gtk::Button, ports: &[u16]) {
    button.set_visible(!ports.is_empty());
    let Some(first) = ports.first() else { return };
    let more = if ports.len() > 1 { "+" } else { "" };
    button.set_label(&format!(":{first}{more}"));
    button.set_action_target_value(Some(&u64::from(*first).to_variant()));
    let verb = if is_web(*first) { "Open" } else { "Copy" };
    let mut tooltip = format!("{verb} localhost:{first}");
    if ports.len() > 1 {
        let others: Vec<_> = ports[1..].iter().map(u16::to_string).collect();
        tooltip.push_str(&format!("\nAlso {}: right click the row", others.join(", ")));
    }
    button.set_tooltip_text(Some(&tooltip));
}

pub(super) fn new_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    // Which row stands out does not depend on the list: see `mark_current`.
    list.set_selection_mode(gtk::SelectionMode::None);
    list
}

pub(super) fn dot() -> gtk::Box {
    gtk::Box::builder()
        .css_classes(["state"])
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build()
}

const MARKS: [&str; 2] = ["drop-before", "drop-after"];

impl Covo {
    pub(super) fn setup_sidebar(self: &Rc<Self>) {
        for list in [&self.list, &self.commands, &self.selector.list] {
            let covo = Rc::downgrade(self);
            list.set_sort_func(move |a, b| {
                let Some(covo) = covo.upgrade() else { return gtk::Ordering::Equal };
                let rows = covo.rows.borrow();
                let place = |row: &gtk::ListBoxRow| rows.iter().position(|r| r.row == *row);
                place(a).cmp(&place(b)).into()
            });
            let covo = Rc::downgrade(self);
            list.connect_row_activated(move |_, row| {
                let Some(covo) = covo.upgrade() else { return };
                let entry = covo.rows.borrow().iter().find(|r| r.row == *row).map(|r| r.entry);
                match entry {
                    Some(Entry::Project(id)) => {
                        covo.selector.button.popdown();
                        covo.show_project(id);
                    }
                    Some(Entry::Tab(id)) => covo.show_tab(id),
                    Some(Entry::Command(id)) => covo.request(Request::Launch { command: id }),
                    None => return,
                }
                covo.focus_terminal();
            });
            self.setup_dragging(list);
        }
        for list in [&self.list, &self.commands] {
            let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
            let covo = Rc::downgrade(self);
            click.connect_pressed(move |click, _, x, y| {
                let (Some(covo), Some(list)) = (covo.upgrade(), click.widget()) else { return };
                let Some(row) = list.downcast_ref::<gtk::ListBox>().and_then(|l| l.row_at_y(y as i32))
                else {
                    return;
                };
                let entry = covo.rows.borrow().iter().find(|r| r.row == row).map(|r| r.entry);
                if let Some(entry) = entry {
                    click.set_state(gtk::EventSequenceState::Claimed);
                    covo.show_menu(&covo.row_menu(entry), &list, x, y);
                }
            });
            list.add_controller(click);
        }
        self.setup_moving();
        if let Some(popover) = self.selector.button.popover() {
            let covo = Rc::downgrade(self);
            popover.connect_closed(move |_| {
                if let Some(covo) = covo.upgrade() {
                    covo.focus_terminal();
                }
            });
        }

        let action = |name: &str, run: fn(&Rc<Self>, u64)| {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::UINT64));
            let covo = Rc::downgrade(self);
            action.connect_activate(move |_, value| {
                if let (Some(covo), Some(value)) = (covo.upgrade(), value.and_then(|v| v.get())) {
                    run(&covo, value);
                }
            });
            self.window.add_action(&action);
        };
        action("project-at", |c, at| {
            let project = c.projects().get((at as usize).saturating_sub(1)).copied();
            if let Some(project) = project.filter(|_| c.window.visible_dialog().is_none()) {
                c.show_project(project);
            }
        });
        for at in 1..=9 {
            let accel = format!("<Alt>{at}");
            self.app.set_accels_for_action(&format!("win.project-at(uint64 {at})"), &[&accel]);
        }
        action("rename-tab", |c, id| {
            if let Some(tab) = c.tab(id) {
                c.rename(&tab);
            }
        });
        action("open-beside", |c, id| c.open_beside(id));
        action("open-port", |c, port| c.open_port(port as u16));
        action("copy-port", |c, port| c.copy_port(port as u16));
        action("close-tab", |c, id| {
            if let Some(tab) = c.tab(id) {
                c.ask_close(&tab);
            }
        });
        action("edit-command", |c, id| c.edit_saved(id));
        action("command-history", |c, id| c.show_history(Some(id)));
        for (name, start) in [("start-project", true), ("stop-project", false)] {
            let action = gio::SimpleAction::new(name, None);
            let covo = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(covo) = covo.upgrade() else { return };
                let project = covo.project.get();
                covo.request(match start {
                    true => Request::StartProject { project },
                    false => Request::StopProject { project },
                });
            });
            self.window.add_action(&action);
        }
        let types = glib::VariantTy::new("(btt)").expect("it is a valid type");
        let move_to = gio::SimpleAction::new("move-to", Some(types));
        let covo = Rc::downgrade(self);
        move_to.connect_activate(move |_, value| {
            let value = value.and_then(|v| v.get::<(bool, u64, u64)>());
            let (Some(covo), Some((command, id, project))) = (covo.upgrade(), value) else { return };
            let project = Some(project).filter(|p| *p != 0);
            covo.request(if command {
                Request::MoveCommand { command: id, before: None, project }
            } else {
                Request::MoveTab { id, before: None, project }
            });
        });
        self.window.add_action(&move_to);
    }

    pub(super) fn open_port(&self, port: u16) {
        if !is_web(port) {
            return self.copy_port(port);
        }
        let toasts = self.toasts.clone();
        gtk::UriLauncher::new(&ports::address(port)).launch(
            Some(&self.window),
            gio::Cancellable::NONE,
            move |result| {
                if let Err(error) = result {
                    toasts.add_toast(adw::Toast::new(&format!("Could not open the port: {error}")));
                }
            },
        );
    }

    fn copy_port(&self, port: u16) {
        let address = format!("localhost:{port}");
        self.window.clipboard().set_text(&address);
        self.toast(&format!("Copied {address}"));
    }

    pub(super) fn project_named(&self, id: Option<u64>) -> Option<Project> {
        self.state.borrow().projects.iter().find(|p| Some(p.id) == id).cloned()
    }

    /// The daemon in use may be from before projects.
    pub(super) fn has_projects(&self) -> bool {
        if self.revision.get() < 3 {
            self.toast("To use projects, finish the update: Menu > Stop everything and quit");
            return false;
        }
        true
    }

    /// As in the selector.
    pub(super) fn projects(&self) -> Vec<Option<u64>> {
        listed_projects(&self.state.borrow(), self.project.get())
    }

    /// Go to the next or previous project, around the ends.
    pub(super) fn step_project(self: &Rc<Self>, by: i32) {
        let projects = self.projects();
        let at = projects.iter().position(|p| *p == self.project.get());
        if let Some(at) = at.filter(|_| self.window.visible_dialog().is_none()) {
            let next = (at as i32 + by).rem_euclid(projects.len() as i32);
            self.show_project(projects[next as usize]);
        }
    }

    // ---- Rows ------------------------------------------------------------

    fn list_of(&self, entry: Entry) -> &gtk::ListBox {
        match entry {
            Entry::Project(_) => &self.selector.list,
            Entry::Tab(_) => &self.list,
            Entry::Command(_) => &self.commands,
        }
    }

    /// Bring the rows up to date. Terminals must be in `tabs` already.
    pub(super) fn sync_rows(self: &Rc<Self>) {
        let state = self.state.borrow().clone();
        let project = self.project.get();
        let mut old = self.rows.take();
        let before: Vec<_> = old.iter().map(|r| r.row.clone()).collect();
        let mut added = Vec::new();
        let mut rows = Vec::new();
        for (entry, look) in wanted_rows(&state, project) {
            let row = match old.iter().position(|r| r.entry == entry && r.look == look) {
                Some(index) => old.remove(index).row,
                None => {
                    let row = match (&look, entry) {
                        (Look::Project(look), _) => project_row(look),
                        (Look::Command(look), _) => self.command_row(look),
                        (Look::Tab, Entry::Tab(id)) => {
                            let Some(tab) = self.tab(id) else { continue };
                            tab.row.clone()
                        }
                        (Look::Tab, _) => continue,
                    };
                    added.push((entry, row.clone()));
                    row
                }
            };
            rows.push(Row { row, entry, look });
        }
        let changed = !added.is_empty() || !rows.iter().map(|r| &r.row).eq(&before);
        self.rows.replace(rows);
        for row in old {
            self.list_of(row.entry).remove(&row.row);
        }
        for (entry, row) in added {
            self.list_of(entry).append(&row);
        }
        if changed {
            for list in [&self.list, &self.commands, &self.selector.list] {
                list.invalidate_sort();
            }
        }
        self.update_selector(&state);
        self.together.update(&state, project);
        self.mark_current();
    }

    fn update_selector(&self, state: &State) {
        let Selector { button, name, dot, edit, .. } = &self.selector;
        let project = self.project.get();
        let some = !state.projects.is_empty();
        button.set_visible(some);
        edit.set_sensitive(project.is_some());
        // Without projects these keys go to the shell.
        for action in ["project-at", "previous-project", "next-project"] {
            let action = self.window.lookup_action(action);
            if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
                action.set_enabled(some);
            }
        }
        name.set_text(project_name(state, project));
        let rows = self.rows.borrow();
        let others = rows.iter().filter_map(|r| match (&r.look, r.entry) {
            (Look::Project(look), Entry::Project(id)) if id != project => Some(look),
            _ => None,
        });
        let wrong: Vec<_> = others.filter(|o| o.problem.is_some()).collect();
        let worst = worst(wrong.iter().filter_map(|w| w.worst));
        dot.set_visible(worst.is_some());
        set_state(dot, worst);
        let mut tooltip = "Go to another project".to_owned();
        for look in wrong {
            let problem = look.problem.as_deref().unwrap_or_default();
            tooltip.push_str(&format!("\n{}: {problem}", look.name));
        }
        button.set_tooltip_text(Some(&tooltip));
    }

    /// Terminals of the project in view as listed, those of saved commands included, except
    /// the ones hidden by the user.
    pub(super) fn listed_tabs(&self) -> Vec<Rc<Tab>> {
        let (rows, tabs) = (self.rows.borrow(), self.tabs.borrow());
        let of = |entry| match entry {
            Entry::Tab(id) => tabs.iter().find(|t| t.id == id),
            Entry::Command(id) => tabs.iter().find(|t| t.info().saved == Some(id)),
            Entry::Project(_) => None,
        };
        rows.iter().filter_map(|r| of(r.entry)).filter(|t| !t.info().hidden).cloned().collect()
    }

    /// Make what is in view stand out, what is in front more.
    pub(super) fn mark_current(&self) {
        let is = |tab: &Option<Rc<Tab>>, entry| match entry {
            Entry::Project(_) => false,
            Entry::Tab(id) => tab.as_ref().is_some_and(|t| t.id == id),
            Entry::Command(id) => tab.as_ref().is_some_and(|t| t.info().saved == Some(id)),
        };
        let (front, other) = (self.selected(), self.other());
        for row in self.rows.borrow().iter() {
            let current = match row.entry {
                Entry::Project(id) => id == self.project.get(),
                entry => is(&front, entry),
            };
            for (class, on) in [("current", current), ("beside", is(&other, row.entry))] {
                if on {
                    row.row.add_css_class(class);
                } else {
                    row.row.remove_css_class(class);
                }
            }
        }
    }

    fn command_row(self: &Rc<Self>, look: &CommandLook) -> gtk::ListBoxRow {
        let CommandLook { command, status, stopped, asking, outcome, next, kept, failure, ports } = look;
        let (id, kept) = (command.id, *kept);
        let waiting = *status == Some(Status::Waiting);
        let ended = matches!(status, Some(Status::Idle | Status::Failed(_)));
        let running = status.is_some() && !waiting && !ended;
        let health = match outcome {
            _ if waiting => Some(Health::Waiting),
            _ if asking.is_some() => Some(Health::Asking),
            Some(outcome) => Some(if outcome.failed { Health::Failed } else { Health::Done }),
            None if running => Some(Health::Running),
            None if matches!(status, Some(Status::Failed(_))) => Some(Health::Failed),
            None => failure.as_ref().map(|_| Health::Failed),
        };
        let dot = dot();
        set_state(&dot, health);
        let lead = gtk::Overlay::builder().child(&dot).margin_start(4).css_classes(["lead"]).build();
        if status.is_none() {
            // With the pointer on the row, what a click does.
            let start = gtk::Image::from_icon_name("media-playback-start-symbolic");
            start.set_pixel_size(12);
            lead.add_overlay(&start);
            lead.add_css_class("startable");
        } else if *status == Some(Status::Idle) && !stopped {
            let done = gtk::Image::from_icon_name("object-select-symbolic");
            done.set_pixel_size(12);
            lead.add_overlay(&done);
            lead.add_css_class(if outcome.is_some() { "ended-news" } else { "ended" });
        }
        let label = gtk::Label::builder()
            .label(command.name())
            .xalign(0.)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.add_css_class("terminal-row");
        content.append(&lead);
        content.append(&label);
        let next = next.map(|at| schedule::moment(at, schedule::now()));
        if let Some(next) = next.as_ref().filter(|_| !running) {
            let time = gtk::Label::new(Some(next));
            time.set_css_classes(&["caption", "dim-label", "numeric"]);
            content.append(&time);
        }
        let port = port_button();
        set_ports(&port, ports);
        content.append(&port);
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tools.append(&self.edit_button(id));
        if command.keep_alive && (kept || running) {
            let keep = self.keep_button(id);
            show_kept(&keep, kept);
            // Only what is out of the ordinary is always in sight.
            keep.add_css_class(if kept { "close" } else { "paused" });
            tools.append(&keep);
        }
        content.append(&tools);
        let state = match (running, failure) {
            (_, reason) if waiting => {
                format!("Stopped, restarting soon\n{}", reason.clone().unwrap_or_default())
            }
            _ if asking.is_some() => {
                format!("Waiting for you: click to answer\n{}", asking.as_deref().unwrap_or_default())
            }
            _ if *status == Some(Status::Idle) => "Ended: click to see the output".to_owned(),
            _ if outcome.is_some() => describe(outcome.as_ref()),
            (true, _) if kept => "Running, keep alive on".to_owned(),
            (true, _) if command.keep_alive => "Running, keep alive paused".to_owned(),
            (true, _) => "Running: click to view it".to_owned(),
            (_, Some(reason)) => format!("Failed:\n{reason}"),
            _ => "Click to start it".to_owned(),
        };
        let automatic = match (&command.schedule, next) {
            (Some(schedule), Some(next)) => format!("\n{}, next: {next}", schedule.describe()),
            _ => String::new(),
        };
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .selectable(false)
            .tooltip_text(format!("{}\n{}{automatic}", command.command, state.trim_end()))
            .build();
        row
    }

    fn edit_button(self: &Rc<Self>, id: u64) -> gtk::Button {
        let edit = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Edit or delete")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular", "close"])
            .build();
        let covo = Rc::downgrade(self);
        edit.connect_clicked(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.edit_saved(id);
            }
        });
        edit
    }

    fn edit_saved(self: &Rc<Self>, id: u64) {
        let command = self.state.borrow().commands.iter().find(|c| c.id == id).cloned();
        if let Some(command) = command {
            self.edit_command(command);
        }
    }

    /// Pauses and resumes keep alive.
    fn keep_button(self: &Rc<Self>, id: u64) -> gtk::Button {
        let keep = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let covo = Rc::downgrade(self);
        keep.connect_clicked(move |_| {
            if let Some(covo) = covo.upgrade() {
                let on = !covo.state.borrow().kept.contains(&id);
                covo.request(Request::Keep { command: id, on });
            }
        });
        keep
    }

    // ---- Dragging --------------------------------------------------------

    /// Dragging a row within its list changes the order.
    fn setup_dragging(self: &Rc<Self>, list: &gtk::ListBox) {
        // Both sit on the list, as its rows may be replaced meanwhile.
        let source = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
        let covo = Rc::downgrade(self);
        source.connect_prepare(move |source, x, y| {
            let covo = covo.upgrade()?;
            let list = source.widget().and_downcast::<gtk::ListBox>()?;
            let row = list.row_at_y(y as i32)?;
            let entry = covo.rows.borrow().iter().find(|r| r.row == row).map(|r| r.entry)?;
            if entry == Entry::Project(None) {
                return None;
            }
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            let at = list.compute_point(&row, &point)?;
            let image = gtk::WidgetPaintable::new(Some(&row)).current_image();
            source.set_icon(Some(&image), at.x() as i32, at.y() as i32);
            covo.dragged.set(Some(entry));
            // Only we look at it, so the value does not matter.
            Some(gtk::gdk::ContentProvider::for_value(&0i32.to_value()))
        });
        let covo = Rc::downgrade(self);
        source.connect_drag_end(move |_, _, _| {
            if let Some(covo) = covo.upgrade() {
                covo.dragged.set(None);
                covo.mark_drop(None);
                if !covo.selector.button.is_active() {
                    covo.focus_terminal();
                }
            }
        });
        list.add_controller(source);

        let target = gtk::DropTarget::new(glib::Type::I32, gtk::gdk::DragAction::MOVE);
        let covo = Rc::downgrade(self);
        target.connect_accept(move |target, _| {
            let Some(covo) = covo.upgrade() else { return false };
            covo.dragged.get().is_some_and(|d| target.widget().as_ref() == Some(covo.list_of(d).upcast_ref()))
        });
        let covo = Rc::downgrade(self);
        target.connect_motion(move |_, _, y| {
            let Some(covo) = covo.upgrade() else { return gtk::gdk::DragAction::empty() };
            let place = covo.dragged.get().and_then(|entry| covo.drop_place(entry, y));
            covo.mark_drop(place.as_ref());
            gtk::gdk::DragAction::MOVE
        });
        let covo = Rc::downgrade(self);
        target.connect_leave(move |_| {
            if let Some(covo) = covo.upgrade() {
                covo.mark_drop(None);
            }
        });
        let covo = Rc::downgrade(self);
        target.connect_drop(move |_, _, _, y| {
            let Some(covo) = covo.upgrade() else { return false };
            let Some(entry) = covo.dragged.get() else { return false };
            let Some(Place { before, .. }) = covo.drop_place(entry, y) else { return false };
            if covo.revision.get() < 1 {
                covo.toast("To reorder, finish the update: Menu > Stop everything and quit");
                return false;
            }
            let project = covo.project.get();
            covo.request(match entry {
                Entry::Tab(id) => Request::MoveTab { id, before, project },
                Entry::Command(command) => Request::MoveCommand { command, before, project },
                Entry::Project(Some(project)) => Request::MoveProject { project, before },
                Entry::Project(None) => return false,
            });
            true
        });
        list.add_controller(target);
    }

    fn drop_place(&self, entry: Entry, y: f64) -> Option<Place> {
        let rows = self.rows.borrow();
        let list = self.list_of(entry);
        let same = rows.iter().filter(|r| discriminant(&r.entry) == discriminant(&entry));
        let mut last = None;
        for row in same {
            let bounds = row.row.compute_bounds(list)?;
            let above = y < f64::from(bounds.y() + bounds.height() / 2.);
            // Whatever is in no project stays last.
            if above || row.entry == Entry::Project(None) {
                let before = match row.entry {
                    Entry::Tab(id) | Entry::Command(id) => Some(id),
                    Entry::Project(id) => id,
                };
                return Some(Place { before, mark: (row.row.clone(), "drop-before") });
            }
            last = Some(row);
        }
        last.map(|row| Place { before: None, mark: (row.row.clone(), "drop-after") })
    }

    fn mark_drop(&self, place: Option<&Place>) {
        for row in self.rows.borrow().iter() {
            for class in MARKS {
                if place.is_some_and(|p| p.mark.0 == row.row && p.mark.1 == class) {
                    row.row.add_css_class(class);
                } else {
                    row.row.remove_css_class(class);
                }
            }
        }
    }

    /// Dropping something on the selector asks which project to move it to.
    fn setup_moving(self: &Rc<Self>) {
        let target = gtk::DropTarget::new(glib::Type::I32, gtk::gdk::DragAction::MOVE);
        let movable = |covo: &Self| {
            covo.dragged.get().filter(|d| !matches!(d, Entry::Project(_)))
        };
        let covo = Rc::downgrade(self);
        target.connect_accept(move |_, _| covo.upgrade().is_some_and(|c| movable(&c).is_some()));
        let covo = Rc::downgrade(self);
        target.connect_drop(move |_, _, x, y| {
            let Some(covo) = covo.upgrade() else { return false };
            let Some(entry) = movable(&covo) else { return false };
            // Once dragging is over, or the menu would close with it.
            glib::timeout_add_local_once(Duration::from_millis(50), move || {
                let button = covo.selector.button.clone();
                covo.show_menu(&covo.move_menu(entry), button.upcast_ref(), x, y);
            });
            true
        });
        self.selector.button.add_controller(target);
    }

    // ---- Menus -----------------------------------------------------------

    /// The other projects, as places to move something to.
    fn move_menu(&self, entry: Entry) -> gio::Menu {
        let menu = gio::Menu::new();
        let (command, id) = match entry {
            Entry::Tab(id) => (false, id),
            Entry::Command(id) => (true, id),
            Entry::Project(_) => return menu,
        };
        let state = self.state.borrow();
        let all = state.projects.iter().map(|p| Some(p.id)).chain([None]);
        for project in all.filter(|p| *p != self.project.get()) {
            // An underscore would mark a keyboard shortcut.
            let name = project_name(&state, project).replace('_', "__");
            let item = gio::MenuItem::new(Some(&format!("Move to {name}")), None);
            let target = (command, id, project.unwrap_or(0)).to_variant();
            item.set_action_and_target_value(Some("win.move-to"), Some(&target));
            menu.append_item(&item);
        }
        menu
    }

    /// Move the terminal in front to another project, and go there with it.
    pub(super) fn choose_project(self: &Rc<Self>) {
        let Some(tab) = self.selected().filter(|_| self.window.visible_dialog().is_none()) else {
            return;
        };
        let state = self.state.borrow();
        let recent = self.recent.borrow();
        let mut projects: Vec<_> = state.projects.iter().map(|p| Some(p.id)).collect();
        projects.push(None);
        projects.retain(|p| *p != tab.info().project);
        // The sort is stable: the others stay as in the selector.
        projects.sort_by_key(|p| recent.iter().position(|r| r == p).unwrap_or(usize::MAX));
        if state.projects.is_empty() || projects == [None] {
            return self.toast("There is no other project: add one from the selector");
        }
        let (id, saved) = (tab.id, tab.info().saved);
        let items = projects.into_iter().map(|project| {
            let covo = Rc::downgrade(self);
            let folder = state.projects.iter().find(|p| Some(p.id) == project).map(|p| p.folder.clone());
            switcher::Item {
                icon: "folder-symbolic",
                name: project_name(&state, project).to_owned(),
                detail: folder.as_deref().map(|f| shorten(&expand(f))).unwrap_or_default(),
                kind: "",
                run: Box::new(move || {
                    let Some(covo) = covo.upgrade() else { return };
                    // Closed meanwhile, as nobody had used it.
                    if covo.tab(id).is_none() {
                        let folder = folder.as_deref().map(expand);
                        return covo.request(Request::Open { folder, project, text: None });
                    }
                    covo.following.set(Some((id, project)));
                    covo.request(match saved {
                        Some(command) => Request::MoveCommand { command, before: None, project },
                        None => Request::MoveTab { id, before: None, project },
                    });
                }),
                port: None,
            }
        });
        let items = items.collect();
        drop((state, recent));
        let covo = Rc::downgrade(self);
        switcher::present(&self.window, "Move to project", "Move to project…", items, "", move || {
            if let Some(covo) = covo.upgrade() {
                covo.focus_terminal();
            }
        });
    }

    fn row_menu(&self, entry: Entry) -> gio::Menu {
        let menu = gio::Menu::new();
        let add = |label: &str, action: &str, id: u64| {
            let item = gio::MenuItem::new(Some(label), None);
            item.set_action_and_target_value(Some(action), Some(&id.to_variant()));
            menu.append_item(&item);
        };
        let add_moving = || {
            if !self.state.borrow().projects.is_empty() {
                menu.append_section(None, &self.move_menu(entry));
            }
        };
        let add_ports = |tab: Option<&Rc<Tab>>| {
            let section = gio::Menu::new();
            let ports = tab.map(|t| t.info().ports.clone()).unwrap_or_default();
            for port in ports.into_iter().take(5) {
                let mut items = vec![("Copy", "win.copy-port")];
                if is_web(port) {
                    items.insert(0, ("Open", "win.open-port"));
                }
                for (verb, action) in items {
                    let item = gio::MenuItem::new(Some(&format!("{verb} localhost:{port}")), None);
                    item.set_action_and_target_value(Some(action), Some(&u64::from(port).to_variant()));
                    section.append_item(&item);
                }
            }
            if section.n_items() > 0 {
                menu.append_section(None, &section);
            }
        };
        match entry {
            Entry::Tab(id) => {
                add("Open beside", "win.open-beside", id);
                add("Rename…", "win.rename-tab", id);
                add("Close", "win.close-tab", id);
                add_ports(self.tab(id).as_ref());
                add_moving();
            }
            Entry::Command(id) => {
                let tabs = self.tabs.borrow();
                let running = tabs.iter().find(|t| t.info().saved == Some(id) && self.in_view(t));
                if let Some(tab) = running {
                    add("Open beside", "win.open-beside", tab.id);
                }
                add("Edit…", "win.edit-command", id);
                add("History…", "win.command-history", id);
                add_ports(tabs.iter().find(|t| t.info().saved == Some(id)));
                add_moving();
            }
            Entry::Project(_) => (),
        }
        menu
    }

    fn show_menu(self: &Rc<Self>, menu: &gio::Menu, parent: &gtk::Widget, x: f64, y: f64) {
        let popover = gtk::PopoverMenu::builder()
            .menu_model(menu)
            .has_arrow(false)
            .halign(gtk::Align::Start)
            .position(gtk::PositionType::Bottom)
            .pointing_to(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1))
            .build();
        popover.set_parent(parent);
        popover.connect_closed(|popover| {
            // The chosen action runs after closing.
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        // Measured right away, it would come out too short.
        glib::idle_add_local_once(move || popover.popup());
    }

    // ---- Projects --------------------------------------------------------

    /// Dialog for a new project (id 0), which takes the terminal, or an existing one.
    pub(super) fn edit_project(self: &Rc<Self>, project: Project, tab: Option<u64>) {
        if !self.has_projects() {
            return;
        }
        let new = project.id == 0;
        let row = |title: &str, text: &str| {
            adw::EntryRow::builder().title(title).text(text).activates_default(true).build()
        };
        let name = row("Name", &project.name);
        let folder = row("Folder (empty: home)", &project.folder);
        let group = adw::PreferencesGroup::new();
        group.add(&name);
        group.add(&folder);
        let heading = if new { "New project" } else { "Edit project" };
        let body = (!new).then_some("Deleting it keeps its terminals and commands.");
        let dialog = adw::AlertDialog::new(Some(heading), body);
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
            name,
            #[weak]
            folder,
            move || {
                let exists = expand(&folder.text()).is_dir();
                if exists {
                    folder.remove_css_class("error");
                } else {
                    folder.add_css_class("error");
                }
                dialog.set_response_enabled("save", exists && !name.text().trim().is_empty());
            }
        );
        check();
        name.connect_changed(glib::clone!(
            #[strong]
            check,
            move |_| check()
        ));
        folder.connect_changed(move |_| check());

        let covo = self.clone();
        let first = name.clone();
        dialog.connect_response(None, move |_, response| match response {
            "save" => covo.request(Request::PutProject {
                project: Project {
                    name: name.text().trim().to_owned(),
                    folder: folder.text().trim().to_owned(),
                    ..project.clone()
                },
                tab,
            }),
            "delete" => covo.request(Request::RemoveProject { project: project.id }),
            _ => (),
        });
        dialog.present(Some(&self.window));
        dialog.set_focus(Some(&first));
    }

    /// The one with the current terminal's folder.
    pub(super) fn starred(&self, folder: &Path) -> Option<Project> {
        let state = self.state.borrow();
        state.projects.iter().find(|p| expand(&p.folder) == folder).cloned()
    }

    /// Make a project of the current terminal's folder, or edit the one there is.
    pub(super) fn star(self: &Rc<Self>) {
        let Some(tab) = self.selected() else { return };
        let Some(folder) = tab.info().folder.clone() else { return };
        if let Some(project) = self.starred(&folder) {
            self.edit_project(project, None);
        } else if self.has_projects() {
            let own = tab.info().saved.is_none();
            let project = Project::from_folder(&folder);
            self.request(Request::PutProject { project, tab: own.then_some(tab.id) });
            tab.view.grab_focus();
        }
    }
}

fn show_kept(button: &gtk::Button, kept: bool) {
    let (icon, tooltip) = if kept {
        ("media-playback-pause-symbolic", "Pause keep alive: if it stops, it stays stopped")
    } else {
        ("media-playlist-repeat-symbolic", "Resume keep alive")
    };
    button.set_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
}

impl Health {
    pub(super) fn of(tab: &TabInfo) -> Self {
        match tab.status {
            _ if tab.asking.is_some() => Self::Asking,
            _ if tab.outcome.as_ref().is_some_and(|o| o.failed) => Self::Failed,
            _ if tab.outcome.is_some() => Self::Done,
            Status::Idle => Self::Idle,
            Status::Running => Self::Running,
            Status::Waiting => Self::Waiting,
            Status::Failed(_) => Self::Failed,
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Asking => "asking",
            Self::Failed => "failed",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Waiting => "restarting",
            Self::Done => "finished",
            Self::Asking => "waiting for you",
            Self::Failed => "failed",
        }
    }
}

/// How the program of a terminal ended what it was doing.
pub(super) fn describe(outcome: Option<&Outcome>) -> String {
    let Some(outcome) = outcome else { return String::new() };
    let what = if outcome.failed { "Stopped with an error" } else { "Finished" };
    format!("{what}\n{}", outcome.text.as_deref().unwrap_or_default()).trim_end().to_owned()
}

/// The state in a row's dot.
pub(super) fn set_state(dot: &gtk::Box, health: Option<Health>) {
    for each in [Health::Running, Health::Waiting, Health::Done, Health::Asking, Health::Failed] {
        if health == Some(each) {
            dot.add_css_class(each.class());
        } else {
            dot.remove_css_class(each.class());
        }
    }
}

fn project_row(look: &ProjectLook) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.add_css_class("terminal-row");
    let dot = dot();
    set_state(&dot, look.worst);
    // It leaves its room, so that names line up.
    dot.set_opacity(if look.worst.is_some() { 1. } else { 0. });
    dot.set_margin_start(4);
    content.append(&dot);
    let label = |text: &str| {
        gtk::Label::builder().label(text).xalign(0.).ellipsize(pango::EllipsizeMode::End).build()
    };
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.append(&label(&look.name));
    if let Some(problem) = &look.problem {
        let problem = label(problem);
        problem.add_css_class("caption");
        problem.add_css_class(match look.worst {
            Some(Health::Failed) => "error",
            Some(Health::Done) => "success",
            _ => "warning",
        });
        text.append(&problem);
    }
    content.append(&text);
    if look.open > 0 {
        let count = label(&look.open.to_string());
        count.set_margin_end(4);
        count.set_css_classes(&["caption", "dim-label", "numeric"]);
        content.append(&count);
    }
    gtk::ListBoxRow::builder().child(&content).tooltip_text(&look.details).build()
}

fn project_name(state: &State, id: Option<u64>) -> &str {
    state.projects.iter().find(|p| Some(p.id) == id).map_or("Other", |p| &p.name)
}

/// Whether anything is in no project.
pub(super) fn has_other(state: &State) -> bool {
    state.tabs.iter().any(|t| t.project.is_none())
        || state.commands.iter().any(|c| c.project.is_none())
}

/// What is in no project comes last, if there is any or it is in view.
fn listed_projects(state: &State, current: Option<u64>) -> Vec<Option<u64>> {
    let other = current.is_none() || has_other(state);
    state.projects.iter().map(|p| Some(p.id)).chain(other.then_some(None)).collect()
}

/// Every row in order: all the projects, then the terminals and the saved commands of the
/// one in view. The terminal of a saved command is reached from the command.
fn wanted_rows(state: &State, current: Option<u64>) -> Vec<(Entry, Look)> {
    let mut rows = Vec::new();
    for id in listed_projects(state, current) {
        rows.push((Entry::Project(id), Look::Project(project_look(state, id))));
    }
    for tab in state.tabs.iter().filter(|t| t.project == current && is_session(state, t)) {
        rows.push((Entry::Tab(tab.id), Look::Tab));
    }
    for command in state.commands.iter().filter(|c| c.project == current) {
        let tab = state.tabs.iter().find(|t| t.saved == Some(command.id));
        let look = CommandLook {
            command: command.clone(),
            status: tab.map(|t| t.status),
            stopped: tab.is_some_and(|t| t.ended() && t.stops > 0),
            asking: tab.and_then(|t| t.asking.clone()),
            outcome: tab.and_then(|t| t.outcome.clone()),
            next: state.next.iter().find(|n| n.0 == command.id).map(|n| n.1),
            kept: state.kept.contains(&command.id),
            failure: state.failure(command.id).map(str::to_owned),
            ports: tab.map(|t| t.ports.clone()).unwrap_or_default(),
        };
        rows.push((Entry::Command(command.id), Look::Command(look)));
    }
    rows
}

/// If a saved command is deleted while it runs, what is left is an ordinary terminal.
fn is_session(state: &State, tab: &TabInfo) -> bool {
    !tab.saved.is_some_and(|id| state.commands.iter().any(|c| c.id == id))
}

fn worst(all: impl Iterator<Item = Health>) -> Option<Health> {
    all.reduce(|a, b| if b > a { b } else { a })
}

fn project_look(state: &State, id: Option<u64>) -> ProjectLook {
    let tabs = || state.tabs.iter().filter(|t| t.project == id);
    let mut all: Vec<_> = tabs().map(|t| (Health::of(t), t.name.as_str())).collect();
    for command in state.commands.iter().filter(|c| c.project == id) {
        // While it has a terminal, that tells how it is doing.
        let ended = !state.tabs.iter().any(|t| t.saved == Some(command.id));
        if ended && state.failure(command.id).is_some() {
            all.push((Health::Failed, command.name()));
        }
    }
    let worst = worst(all.iter().map(|a| a.0));
    let mut worse = all.iter().filter(|a| Some(a.0) == worst);
    let first = worse.next();
    let others = worse.count();
    let problem = first.filter(|f| f.0 >= Health::Waiting).map(|(health, name)| {
        let more = if others > 0 { format!(", +{others} more") } else { String::new() };
        format!("{name} {}{more}", health.describe())
    });

    const LISTED: usize = 12;
    let mut lines = Vec::new();
    use Health::*;
    for health in [Failed, Asking, Done, Waiting, Running, Idle] {
        let names: Vec<_> = all.iter().filter(|a| a.0 == health).map(|a| a.1).collect();
        if !names.is_empty() {
            lines.push(format!("{} {}:", names.len(), health.describe()));
            lines.extend(names.iter().take(LISTED).map(|n| format!("   {n}")));
            if names.len() > LISTED {
                lines.push(format!("   and {} more", names.len() - LISTED));
            }
        }
    }
    let details = if lines.is_empty() { "Nothing open".to_owned() } else { lines.join("\n") };
    let open = tabs().filter(|t| is_session(state, t)).count();
    ProjectLook { name: project_name(state, id).to_owned(), worst, open, problem, details }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64, name: &str, status: Status, project: Option<u64>) -> TabInfo {
        TabInfo {
            id,
            name: name.into(),
            custom_name: None,
            status,
            folder: None,
            command: None,
            can_restart: false,
            saved: None,
            stops: 0,
            hidden: false,
            project,
            asking: None,
            outcome: None,
            ports: Vec::new(),
            root: 0,
            used: true,
        }
    }

    fn state() -> State {
        let project = |id| Project { id, name: format!("p{id}"), folder: String::new() };
        let command = |id, project| Command {
            id,
            label: format!("c{id}"),
            project,
            ..Default::default()
        };
        State {
            projects: vec![project(2), project(1)],
            commands: vec![command(1, Some(1)), command(2, None), command(3, Some(2))],
            tabs: vec![
                tab(10, "a", Status::Running, Some(1)),
                tab(11, "b", Status::Idle, None),
                tab(12, "c", Status::Idle, Some(2)),
                TabInfo { saved: Some(3), ..tab(13, "c3", Status::Running, Some(2)) },
            ],
            ..Default::default()
        }
    }

    fn entries(state: &State, current: Option<u64>) -> Vec<Entry> {
        wanted_rows(state, current).iter().map(|r| r.0).collect()
    }

    #[test]
    fn order() {
        use Entry::*;
        let mut state = state();
        let projects = [Project(Some(2)), Project(Some(1)), Project(None)];
        assert_eq!(entries(&state, Some(2))[..3], projects);
        // A saved command that runs stays among the commands, once.
        assert_eq!(entries(&state, Some(2))[3..], [Tab(12), Command(3)]);
        assert_eq!(entries(&state, Some(1))[3..], [Tab(10), Command(1)]);
        assert_eq!(entries(&state, None)[3..], [Tab(11), Command(2)]);
        // Nothing outside projects: only listed while in view.
        state.tabs.remove(1);
        state.commands.remove(1);
        assert_eq!(entries(&state, Some(1))[..2], projects[..2]);
        assert_eq!(entries(&state, Some(1)).len(), 4);
        assert_eq!(entries(&state, None), projects);
        // A deleted command leaves an ordinary terminal.
        state.commands.clear();
        assert_eq!(entries(&state, Some(2))[2..], [Tab(12), Tab(13)]);
    }

    #[test]
    fn summaries() {
        let mut state = state();
        let look = |state: &State, id| project_look(state, Some(id));
        let s = look(&state, 1);
        assert_eq!((s.worst, s.open, s.problem), (Some(Health::Running), 1, None));
        // Running commands give the colour, but only sessions are counted.
        let s = look(&state, 2);
        assert_eq!((s.worst, s.open), (Some(Health::Running), 1));

        // What finished stands out among what runs, but less than what waits.
        let outcome = Some(Outcome { failed: false, text: None });
        state.tabs.push(TabInfo { outcome, ..tab(24, "agent", Status::Running, Some(2)) });
        let s = look(&state, 2);
        assert_eq!((s.worst, s.problem.as_deref()), (Some(Health::Done), Some("agent finished")));

        state.tabs.push(tab(20, "lint", Status::Failed(1), Some(1)));
        state.tabs.push(tab(21, "db", Status::Waiting, Some(1)));
        let asking = Some("Continue?".to_owned());
        state.tabs.push(TabInfo { asking, ..tab(23, "apt", Status::Running, None) });
        let other = project_look(&state, None);
        assert_eq!(other.worst, Some(Health::Asking));
        assert_eq!(other.problem.as_deref(), Some("apt waiting for you"));
        let s = look(&state, 1);
        assert_eq!((s.worst, s.open), (Some(Health::Failed), 3));
        assert_eq!(s.problem.as_deref(), Some("lint failed"));

        // A saved command that failed has no terminal, but counts.
        state.failures.push((1, "why".into()));
        assert_eq!(look(&state, 1).problem.as_deref(), Some("lint failed, +1 more"));
        state.tabs.retain(|t| t.project != Some(1));
        let s = look(&state, 1);
        assert_eq!((s.worst, s.open), (Some(Health::Failed), 0));

        // Running again: the old failure no longer matters.
        state.tabs.push(TabInfo { saved: Some(1), ..tab(22, "c1", Status::Running, Some(1)) });
        assert_eq!(look(&state, 1).worst, Some(Health::Running));

        // It ended and its output is open: among the commands, not one more terminal.
        state.tabs.last_mut().unwrap().status = Status::Failed(1);
        let s = look(&state, 1);
        assert_eq!((s.worst, s.open, s.problem.as_deref()), (Some(Health::Failed), 0, Some("c1 failed")));

        state.tabs.pop();
        state.failures.clear();
        let s = look(&state, 1);
        assert_eq!((s.worst, s.open, s.details.as_str()), (None, 0, "Nothing open"));
    }
}
