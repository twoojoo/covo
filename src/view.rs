//! GTK widget that draws a session and feeds it keyboard and mouse input.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::event::EventListener;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexSearch};
use alacritty_terminal::vte::ansi::{CursorShape, Rgb};
use gtk::{gdk, gio, glib, graphene, pango};

use covo_core::colors::Palette;
use covo_core::find::{self, Link};
use covo_core::session::paste;

use crate::keys;
use crate::open;
use crate::remote::Remote;

const PAD: f32 = 8.;
/// Characters shown of a text about to be pasted.
const SHOWN: usize = 5000;
/// Text being looked for: all of it, and the one in turn.
const FOUND: gdk::RGBA = gdk::RGBA::new(0.96, 0.76, 0.07, 0.35);
const FOUND_CURRENT: gdk::RGBA = gdk::RGBA::new(1., 0.47, 0., 0.65);

#[derive(Clone, Copy)]
struct Metrics {
    width: f32,
    height: f32,
    ascent: f32,
}

/// Neighbouring cells drawn with the same look.
#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Rgb,
    font: usize,
    underline: bool,
    strike: bool,
}

mod imp {
    use super::*;

    pub struct TermView {
        pub session: RefCell<Option<Arc<Remote>>>,
        pub adjustment: gtk::Adjustment,
        pub(super) metrics: Cell<Option<Metrics>>,
        /// Regular, bold, italic, bold italic.
        pub(super) layouts: RefCell<Vec<pango::Layout>>,
        /// Columns and lines that fit, last asked to the daemon.
        pub(super) size: Cell<(usize, usize)>,
        pub(super) im: gtk::IMMulticontext,
        pub(super) preedit: RefCell<String>,
        pub(super) scroll_rest: Cell<f64>,
        pub(super) updating: Cell<bool>,
        /// Mouse button held while the program tracks the mouse.
        pub(super) reported: Cell<Option<u8>>,
        pub(super) last_cell: Cell<(usize, usize)>,
        pub(super) menu: RefCell<Option<gtk::PopoverMenu>>,
        /// Times the system's font size.
        pub(super) zoom: Cell<f64>,
        /// What is looked for. The match in turn is the selection, which keeps its place
        /// as output comes.
        pub(super) search: RefCell<Option<(String, RegexSearch)>>,
        pub(super) links: RefCell<RegexSearch>,
        pub(super) names: RefCell<RegexSearch>,
        /// Where programs in it look for files.
        pub(super) folders: RefCell<Vec<PathBuf>>,
        pub(super) pointer: Cell<Option<(f64, f64)>>,
        pub(super) ctrl: Cell<bool>,
        /// Under the pointer while Ctrl is held.
        pub(super) link: RefCell<Option<Link>>,
        /// Pressed with Ctrl, opened on release. With Shift, its folder is.
        pub(super) pressed_link: RefCell<Option<(Link, bool)>>,
    }

    impl Default for TermView {
        fn default() -> Self {
            Self {
                session: RefCell::default(),
                adjustment: gtk::Adjustment::default(),
                metrics: Cell::default(),
                layouts: RefCell::default(),
                size: Cell::default(),
                im: gtk::IMMulticontext::new(),
                preedit: RefCell::default(),
                scroll_rest: Cell::default(),
                updating: Cell::default(),
                reported: Cell::default(),
                last_cell: Cell::default(),
                menu: RefCell::default(),
                zoom: Cell::new(1.),
                search: RefCell::default(),
                links: RefCell::new(find::links()),
                names: RefCell::new(find::names()),
                folders: RefCell::default(),
                pointer: Cell::default(),
                ctrl: Cell::default(),
                link: RefCell::default(),
                pressed_link: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TermView {
        const NAME: &'static str = "CovoTermView";
        type Type = super::TermView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for TermView {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }

        fn dispose(&self) {
            if let Some(menu) = self.menu.take() {
                menu.unparent();
            }
        }
    }

    impl WidgetImpl for TermView {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (150, 720, -1, -1),
                _ => (100, 440, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.obj().fit(width, height);
            if let Some(menu) = &*self.menu.borrow() {
                menu.present();
            }
        }

        fn realize(&self) {
            self.parent_realize();
            self.im.set_client_widget(Some(&*self.obj()));
        }

        fn unrealize(&self) {
            self.im.set_client_widget(None::<&gtk::Widget>);
            self.parent_unrealize();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct TermView(ObjectSubclass<imp::TermView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TermView {
    pub fn new(session: Arc<Remote>) -> Self {
        let view: Self = glib::Object::new();
        view.imp().session.replace(Some(session));
        view.sync_scrollbar();
        view
    }

    pub fn adjustment(&self) -> &gtk::Adjustment {
        &self.imp().adjustment
    }

    pub fn palette() -> Palette {
        Palette::new(adw::StyleManager::default().is_dark())
    }

    fn session(&self) -> Arc<Remote> {
        self.imp().session.borrow().clone().expect("view without session")
    }

    fn setup(&self) {
        self.set_focusable(true);
        self.set_hexpand(true);
        self.set_vexpand(true);
        self.set_overflow(gtk::Overflow::Hidden);
        self.set_cursor_from_name(Some("text"));

        let style = adw::StyleManager::default();
        style.connect_dark_notify(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_| view.queue_draw()
        ));
        style.connect_monospace_font_name_notify(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_| view.font_changed()
        ));

        self.setup_keyboard();
        self.setup_mouse();
        self.setup_menu();

        self.adjustment().connect_value_changed(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |adjustment| {
                if view.imp().updating.get() {
                    return;
                }
                let session = view.session();
                let mut term = session.term.lock();
                let wanted = term.history_size() as i32 - adjustment.value().round() as i32;
                let delta = wanted - term.grid().display_offset() as i32;
                term.scroll_display(Scroll::Delta(delta));
                drop(term);
                view.queue_draw();
            }
        ));
    }

    pub fn set_zoom(&self, zoom: f64) {
        self.imp().zoom.set(zoom);
        self.font_changed();
    }

    fn font_changed(&self) {
        self.imp().metrics.set(None);
        self.queue_resize();
    }

    // ---- Search ----------------------------------------------------------

    /// Look for a text from the match in turn, or from the bottom, going up.
    /// Returns whether it is there; so does `find_next`.
    pub fn find(&self, query: &str) -> bool {
        let search = find::text(query).map(|regex| (query.to_owned(), regex));
        let empty = search.is_none();
        self.imp().search.replace(search);
        if empty {
            self.session().term.lock().selection = None;
            self.refresh();
            return true;
        }
        self.find_from(false, Direction::Left)
    }

    pub fn is_finding(&self, query: &str) -> bool {
        self.imp().search.borrow().as_ref().is_some_and(|(q, _)| q == query)
    }

    pub fn find_next(&self, older: bool) -> bool {
        self.find_from(true, if older { Direction::Left } else { Direction::Right })
    }

    /// Go to a line found in every terminal: the first like it from the `nth` with the text,
    /// counting from the newest. More may have come since.
    pub fn find_line(&self, query: &str, nth: usize, line: &str) -> bool {
        let Some(mut regex) = find::text(query) else { return false };
        let session = self.session();
        let mut term = session.term.lock();
        let found = find::lines(&term, &mut regex);
        let Some(found) = found.iter().skip(nth).find(|m| find::excerpt(&term, m).0 == line) else {
            return false;
        };
        select(&mut term, found);
        drop(term);
        self.imp().search.replace(Some((query.to_owned(), regex)));
        self.refresh();
        true
    }

    pub fn has_selection(&self) -> bool {
        self.session().term.lock().selection.is_some()
    }

    /// `skip` leaves out the match in turn. Past either end, start again from the other.
    fn find_from(&self, skip: bool, direction: Direction) -> bool {
        let session = self.session();
        let mut search = self.imp().search.borrow_mut();
        let Some((_, regex)) = &mut *search else { return true };
        let mut term = session.term.lock();
        let current = term.selection.as_ref().and_then(|s| s.to_range(&term));
        let origin = match current {
            Some(range) if !skip => range.start,
            Some(range) if direction == Direction::Left => range.start.sub(&*term, Boundary::None, 1),
            Some(range) => range.end.add(&*term, Boundary::None, 1),
            None => {
                let bottom = term.screen_lines() as i32 - 1 - term.grid().display_offset() as i32;
                Point::new(Line(bottom), term.last_column())
            }
        };
        let side = if direction == Direction::Left { Side::Left } else { Side::Right };
        let found = term.search_next(regex, origin, direction, side, None);
        match &found {
            Some(found) => select(&mut term, found),
            None => term.selection = None,
        }
        drop(term);
        drop(search);
        self.refresh();
        found.is_some()
    }

    /// The match in turn stays selected, ready to be copied.
    pub fn end_find(&self) {
        self.imp().search.take();
        self.queue_draw();
    }

    // ---- Links -----------------------------------------------------------

    fn link_at(&self, x: f64, y: f64) -> Option<Link> {
        // Not the closest cell: clicking far from the text must do nothing.
        let m = self.imp().metrics.get()?;
        let col = ((x as f32 - PAD) / m.width).floor();
        let line = ((y as f32 - PAD) / m.height).floor();
        let session = self.session();
        let term = session.term.lock();
        if col < 0. || line < 0. || col >= term.columns() as f32 || line >= term.screen_lines() as f32
        {
            return None;
        }
        let line = Line(line as i32 - term.grid().display_offset() as i32);
        let point = Point::new(line, Column(col as usize));
        let link = find::link_at(&term, point, &mut self.imp().links.borrow_mut());
        link.or_else(|| {
            let folders = self.imp().folders.borrow();
            // Nowhere to look: what is shown comes from another computer.
            if folders.is_empty() {
                return None;
            }
            let exists = |name: &str| find::exists(name, &folders);
            find::file_at(&term, point, &mut self.imp().names.borrow_mut(), exists)
        })
    }

    pub fn set_folders(&self, folders: Vec<PathBuf>) {
        self.imp().folders.replace(folders);
    }

    /// The pointer, Ctrl or the contents changed.
    fn update_link(&self) {
        let imp = self.imp();
        let pointer = imp.pointer.get().filter(|_| imp.ctrl.get());
        let link = pointer.and_then(|(x, y)| self.link_at(x, y));
        if *imp.link.borrow() == link {
            return;
        }
        self.set_cursor_from_name(Some(if link.is_some() { "pointer" } else { "text" }));
        let tip = link.as_ref().and_then(|l| match &l.file {
            Some(file) => Some(format!("{}\nWith Shift: show in its folder", file.path.display())),
            None => l.disguised.then(|| l.uri.clone()),
        });
        self.set_tooltip_text(tip.as_deref());
        imp.link.replace(link);
        self.queue_draw();
    }

    fn set_ctrl(&self, held: bool) {
        self.imp().ctrl.set(held);
        self.update_link();
    }

    fn open_link(&self, link: &Link, folder: bool) {
        let window = self.root().and_downcast::<gtk::Window>();
        match &link.file {
            Some(file) if folder => return open::reveal(&file.path, window.as_ref()),
            Some(file) => return open::open(file, window.as_ref()),
            None => (),
        }
        gtk::UriLauncher::new(&link.uri).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
            if let Err(error) = result {
                eprintln!("cannot open the link: {error}");
            }
        });
    }

    // ---- Input -----------------------------------------------------------

    fn setup_keyboard(&self) {
        let im = &self.imp().im;
        im.connect_commit(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_, text| view.type_bytes(text.as_bytes().to_vec())
        ));
        im.connect_preedit_changed(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |im| {
                view.imp().preedit.replace(im.preedit_string().0.to_string());
                view.queue_draw();
            }
        ));

        let controller = gtk::EventControllerKey::new();
        controller.set_im_context(Some(im));
        controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = view)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, mods| view.key_pressed(key, mods)
        ));
        controller.connect_key_released(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_, key, _, _| {
                if is_ctrl(key) {
                    view.set_ctrl(false);
                }
            }
        ));
        self.add_controller(controller);

        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_| view.focus_changed(true)
        ));
        focus.connect_leave(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_| view.focus_changed(false)
        ));
        self.add_controller(focus);
    }

    fn key_pressed(&self, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        // The state of an event is from just before it.
        if is_ctrl(key) {
            self.set_ctrl(true);
        }
        let session = self.session();
        let mode = *session.term.lock().mode();
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        if shift && !mode.contains(TermMode::ALT_SCREEN) {
            let scroll = match key {
                gdk::Key::Page_Up => Some(Scroll::PageUp),
                gdk::Key::Page_Down => Some(Scroll::PageDown),
                gdk::Key::Home => Some(Scroll::Top),
                gdk::Key::End => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(scroll) = scroll {
                self.scroll(scroll);
                return glib::Propagation::Stop;
            }
        }
        match keys::encode(key, mods, mode) {
            Some(bytes) => {
                self.type_bytes(bytes);
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    }

    /// Send user input, going back to the bottom as any terminal does.
    fn type_bytes(&self, bytes: Vec<u8>) {
        let session = self.session();
        {
            let mut term = session.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        session.write(&bytes);
        self.refresh();
    }

    fn focus_changed(&self, focused: bool) {
        let session = self.session();
        if focused {
            self.imp().im.focus_in();
        } else {
            self.imp().im.focus_out();
            // Its release will not be seen here.
            self.set_ctrl(false);
        }
        if session.term.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
            session.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
        self.queue_draw();
    }

    pub fn copy(&self) {
        let text = self.session().term.lock().selection_to_string();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.clipboard().set_text(&text);
        }
    }

    pub fn paste(&self) {
        self.paste_from(self.clipboard());
    }

    fn paste_from(&self, clipboard: gdk::Clipboard) {
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = view)]
            self,
            async move {
                if let Ok(Some(text)) = clipboard.read_text_future().await {
                    let mode = *view.session().term.lock().mode();
                    if runs_at_once(&text, mode) {
                        view.ask_paste(text.into());
                    } else {
                        view.type_bytes(paste(&text, mode));
                    }
                }
            }
        ));
    }

    /// Show what is about to run before it does.
    fn ask_paste(&self, text: String) {
        let lines = text.trim_end().lines().count().max(1);
        let heading = match lines {
            1 => "Paste and run this?".to_owned(),
            n => format!("Paste and run {n} lines?"),
        };
        let dialog = adw::AlertDialog::new(
            Some(&heading),
            Some("The program in this terminal takes each line right away, as if you pressed Enter."),
        );
        let shown: String = text.trim_end().chars().take(SHOWN).map(visible).collect();
        let label = gtk::Label::builder()
            .label(if text.chars().count() > SHOWN { format!("{shown}…") } else { shown })
            .css_classes(["monospace"])
            .xalign(0.)
            .yalign(0.)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&label)
            .css_classes(["card"])
            .propagate_natural_height(true)
            .max_content_height(240)
            .build();
        dialog.set_extra_child(Some(&scrolled));
        dialog.set_prefer_wide_layout(true);
        dialog.set_content_width(520);
        dialog.add_responses(&[("cancel", "Cancel"), ("paste", "Paste and run")]);
        dialog.set_response_appearance("paste", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.connect_response(
            None,
            glib::clone!(
                #[weak(rename_to = view)]
                self,
                move |_, response| {
                    if response == "paste" {
                        let mode = *view.session().term.lock().mode();
                        view.type_bytes(paste(&text, mode));
                    }
                    view.grab_focus();
                }
            ),
        );
        dialog.present(Some(self));
    }

    // ---- Mouse -----------------------------------------------------------

    fn setup_mouse(&self) {
        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |gesture, count, x, y| view.pressed(gesture, count, x, y)
        ));
        click.connect_released(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_, _, x, y| view.released(x, y)
        ));
        // Also when a drag takes the click over.
        click.connect_unpaired_release(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_, x, y, _, _| view.released(x, y)
        ));
        self.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |controller, x, y| view.moved(controller.current_event_state(), x, y)
        ));
        motion.connect_leave(glib::clone!(
            #[weak(rename_to = view)]
            self,
            move |_| {
                view.imp().pointer.set(None);
                view.update_link();
            }
        ));
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(glib::clone!(
            #[weak(rename_to = view)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, _, dy| {
                let pixels = controller.unit() == gdk::ScrollUnit::Surface;
                view.wheel(dy, pixels, controller.current_event_state());
                glib::Propagation::Stop
            }
        ));
        self.add_controller(scroll);
    }

    fn setup_menu(&self) {
        let model = gio::Menu::new();
        model.append(Some("Copy"), Some("win.copy"));
        model.append(Some("Paste"), Some("win.paste"));
        model.append(Some("Copy last output"), Some("win.copy-output"));
        let menu = gtk::PopoverMenu::from_model(Some(&model));
        menu.set_has_arrow(false);
        menu.set_halign(gtk::Align::Start);
        menu.set_parent(self);
        self.imp().menu.replace(Some(menu));
    }

    /// Cell under the pointer as (column, visible line), and which half of it.
    fn cell_at(&self, x: f64, y: f64) -> (usize, usize, Side) {
        let Some(m) = self.imp().metrics.get() else { return (0, 0, Side::Left) };
        let (cols, lines) = {
            let term = &self.session().term;
            let term = term.lock();
            (term.columns(), term.screen_lines())
        };
        let x = ((x as f32 - PAD) / m.width).max(0.);
        let y = ((y as f32 - PAD) / m.height).max(0.);
        let side = if x.fract() < 0.5 && x < cols as f32 { Side::Left } else { Side::Right };
        ((x as usize).min(cols - 1), (y as usize).min(lines - 1), side)
    }

    fn pressed(&self, gesture: &gtk::GestureClick, count: i32, x: f64, y: f64) {
        self.grab_focus();
        let session = self.session();
        let (col, line, side) = self.cell_at(x, y);
        let state = gesture.current_event_state();
        let button = gesture.current_button();
        let mode = *session.term.lock().mode();

        // Before the program running inside, which could not open it anyway.
        if button == 1 && state.contains(gdk::ModifierType::CONTROL_MASK) {
            let link = self.link_at(x, y);
            if let Some(link) = link {
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                self.imp().pressed_link.replace(Some((link, shift)));
                return;
            }
        }

        // Programs that use the mouse get it, unless Shift is held.
        if mode.intersects(TermMode::MOUSE_MODE) && !state.contains(gdk::ModifierType::SHIFT_MASK) {
            if (1..=3).contains(&button) {
                let code = button as u8 - 1;
                self.imp().reported.set(Some(code));
                self.imp().last_cell.set((col, line));
                self.report_mouse(code, state, col, line, true);
            }
            return;
        }

        match button {
            1 => {
                let kind = match count {
                    1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                let mut term = session.term.lock();
                let point = Point::new(Line(line as i32 - term.grid().display_offset() as i32), Column(col));
                term.selection = Some(Selection::new(kind, point, side));
                drop(term);
                self.queue_draw();
            }
            2 => self.paste_from(self.primary_clipboard()),
            3 => {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if let Some(menu) = &*self.imp().menu.borrow() {
                    menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                    menu.popup();
                }
            }
            _ => (),
        }
    }

    fn moved(&self, state: gdk::ModifierType, x: f64, y: f64) {
        self.imp().pointer.set(Some((x, y)));
        self.set_ctrl(state.contains(gdk::ModifierType::CONTROL_MASK));
        if self.imp().pressed_link.borrow().is_some() {
            return;
        }
        let session = self.session();
        let (col, line, side) = self.cell_at(x, y);
        let mut term = session.term.lock();
        let mode = *term.mode();

        let held = self.imp().reported.get();
        let wants = mode.contains(TermMode::MOUSE_MOTION)
            || (mode.contains(TermMode::MOUSE_DRAG) && held.is_some());
        if wants && !state.contains(gdk::ModifierType::SHIFT_MASK) {
            drop(term);
            if self.imp().last_cell.replace((col, line)) != (col, line) {
                self.report_mouse(32 + held.unwrap_or(3), state, col, line, true);
            }
            return;
        }

        if held.is_some() || !state.contains(gdk::ModifierType::BUTTON1_MASK) {
            return;
        }
        // Dragging past an edge scrolls.
        if y < 0. {
            term.scroll_display(Scroll::Delta(1));
        } else if y > self.height() as f64 {
            term.scroll_display(Scroll::Delta(-1));
        }
        let offset = term.grid().display_offset() as i32;
        if let Some(selection) = &mut term.selection {
            selection.update(Point::new(Line(line as i32 - offset), Column(col)), side);
        }
        drop(term);
        self.refresh();
    }

    fn released(&self, x: f64, y: f64) {
        if let Some((link, shift)) = self.imp().pressed_link.take() {
            if self.link_at(x, y).is_some_and(|l| l.uri == link.uri) {
                self.open_link(&link, shift);
            }
            return;
        }
        if let Some(code) = self.imp().reported.take() {
            let (col, line, _) = self.cell_at(x, y);
            self.report_mouse(code, gdk::ModifierType::empty(), col, line, false);
            return;
        }
        let text = self.session().term.lock().selection_to_string();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.primary_clipboard().set_text(&text);
        }
    }

    fn report_mouse(
        &self,
        mut code: u8,
        state: gdk::ModifierType,
        col: usize,
        line: usize,
        press: bool,
    ) {
        let session = self.session();
        let mode = *session.term.lock().mode();
        if state.contains(gdk::ModifierType::ALT_MASK) {
            code += 8;
        }
        if state.contains(gdk::ModifierType::CONTROL_MASK) {
            code += 16;
        }
        if mode.contains(TermMode::SGR_MOUSE) {
            let end = if press { 'M' } else { 'm' };
            session.write(format!("\x1b[<{code};{};{}{end}", col + 1, line + 1).as_bytes());
        } else if col < 223 && line < 223 {
            let code = if press { code } else { 3 };
            session.write(&[0x1b, b'[', b'M', 32 + code, 33 + col as u8, 33 + line as u8]);
        }
    }

    fn wheel(&self, dy: f64, pixels: bool, state: gdk::ModifierType) {
        let imp = self.imp();
        let height = imp.metrics.get().map_or(16., |m| m.height as f64);
        let total = imp.scroll_rest.get() + if pixels { dy / height } else { dy * 3. };
        let lines = total.trunc() as i32;
        imp.scroll_rest.set(total - lines as f64);
        if lines == 0 {
            return;
        }

        let session = self.session();
        let mode = *session.term.lock().mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let (col, line) = imp.last_cell.get();
            for _ in 0..lines.unsigned_abs().div_ceil(3) {
                self.report_mouse(if lines < 0 { 64 } else { 65 }, state, col, line, true);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs such as less: the wheel moves the cursor.
            let key = if lines < 0 { gdk::Key::Up } else { gdk::Key::Down };
            if let Some(bytes) = keys::encode(key, gdk::ModifierType::empty(), mode) {
                session.write(&bytes.repeat(lines.unsigned_abs() as usize));
            }
        } else {
            self.scroll(Scroll::Delta(-lines));
        }
    }

    fn scroll(&self, scroll: Scroll) {
        self.session().term.lock().scroll_display(scroll);
        self.refresh();
    }

    // ---- Drawing ---------------------------------------------------------

    /// New content: update the scrollbar and redraw.
    pub fn refresh(&self) {
        self.session().clear_dirty();
        self.sync_scrollbar();
        if self.imp().ctrl.get() {
            self.update_link();
        }
        self.queue_draw();
    }

    fn sync_scrollbar(&self) {
        let session = self.session();
        let (history, offset, lines) = {
            let term = session.term.lock();
            (term.history_size(), term.grid().display_offset(), term.screen_lines())
        };
        self.imp().updating.set(true);
        self.adjustment().configure(
            (history - offset) as f64,
            0.,
            (history + lines) as f64,
            1.,
            lines as f64,
            lines as f64,
        );
        self.imp().updating.set(false);
    }

    fn metrics(&self) -> Metrics {
        if let Some(metrics) = self.imp().metrics.get() {
            return metrics;
        }
        let name = adw::StyleManager::default().monospace_font_name();
        let context = self.create_pango_context();
        // Glyph positions must add up to whole columns, whatever the length of the run.
        context.set_round_glyph_positions(false);
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrFontFeatures::new("liga=0, clig=0, calt=0"));

        let layouts: Vec<_> = (0..4)
            .map(|i| {
                let mut font = pango::FontDescription::from_string(&name);
                let size = font.size() as f64 * self.imp().zoom.get();
                if font.is_size_absolute() {
                    font.set_absolute_size(size);
                } else {
                    font.set_size(size.round() as i32);
                }
                if i & 1 != 0 {
                    font.set_weight(pango::Weight::Bold);
                }
                if i & 2 != 0 {
                    font.set_style(pango::Style::Italic);
                }
                let layout = pango::Layout::new(&context);
                layout.set_font_description(Some(&font));
                layout.set_attributes(Some(&attributes));
                layout.set_single_paragraph_mode(true);
                layout
            })
            .collect();

        let scale = pango::SCALE as f32;
        layouts[0].set_text(&"M".repeat(100));
        let (width, height) = layouts[0].size();
        let metrics = Metrics {
            width: width as f32 / scale / 100.,
            height: (height as f32 / scale).ceil(),
            ascent: (layouts[0].baseline() as f32 / scale).round(),
        };
        self.imp().layouts.replace(layouts);
        self.imp().metrics.set(Some(metrics));
        metrics
    }

    fn fit(&self, width: i32, height: i32) {
        let m = self.metrics();
        let cols = (((width as f32 - 2. * PAD) / m.width) as usize).clamp(2, 2000);
        let lines = (((height as f32 - 2. * PAD) / m.height) as usize).clamp(1, 1000);
        if self.imp().size.replace((cols, lines)) == (cols, lines) {
            return;
        }
        self.session().resize(cols as u16, lines as u16, m.width.round() as u16, m.height as u16);
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let m = self.metrics();
        let palette = Self::palette();
        let session = self.session();
        let focused = self.has_focus();
        let term = session.term.lock();
        let content = term.renderable_content();
        let colors = content.colors;
        let offset = content.display_offset as i32;
        let cursor = content.cursor;
        let selection = content.selection;

        let [r, g, b, a] = palette.selection;
        let mut selection_color = gdk::RGBA::new(r, g, b, a);
        let mut found = Vec::new();
        if let Some((_, regex)) = &mut *self.imp().search.borrow_mut() {
            selection_color = FOUND_CURRENT;
            for m in find::visible(&term, regex) {
                // The one in turn has its own colour.
                if !selection.is_some_and(|s| s.contains(*m.start())) {
                    found.extend(find::spans(&term, *m.start(), *m.end()));
                }
            }
        }

        let default_bg = palette.resolve(
            alacritty_terminal::vte::ansi::Color::Named(
                alacritty_terminal::vte::ansi::NamedColor::Background,
            ),
            colors,
        );
        let rect = |x: f32, y: f32, w: f32, h: f32| graphene::Rect::new(x, y, w, h);
        snapshot.append_color(
            &rgba(default_bg),
            &rect(0., 0., self.width() as f32, self.height() as f32),
        );
        // Whole pixels, so that neighbouring backgrounds leave no gap.
        let left = |col: usize| (PAD + col as f32 * m.width).round();
        let fill = |line: i32, from: usize, to: usize, color: &gdk::RGBA| {
            let y = PAD + line as f32 * m.height;
            snapshot.append_color(color, &rect(left(from), y, left(to) - left(from), m.height));
        };

        let mut background: Option<(i32, usize, usize, Rgb)> = None;
        let mut selected: Option<(i32, usize, usize)> = None;
        let mut runs: Vec<(i32, usize, usize, Style, String)> = Vec::new();

        for cell in content.display_iter {
            let line = cell.point.line.0 + offset;
            let col = cell.point.column.0;
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let span = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let is_cursor = cell.point == cursor.point;

            let mut fg = palette.resolve(cell.fg, colors);
            let mut bg = palette.resolve(cell.bg, colors);
            if cell.flags.contains(Flags::DIM) {
                fg = palette.dim(fg);
            }
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if is_cursor && focused && cursor.shape == CursorShape::Block {
                fg = default_bg;
                bg = palette.fg;
            }

            if bg != default_bg {
                match &mut background {
                    Some((l, _, to, color)) if *l == line && *to == col && *color == bg => {
                        *to += span
                    }
                    _ => {
                        if let Some((l, from, to, color)) = background.take() {
                            fill(l, from, to, &rgba(color));
                        }
                        background = Some((line, col, col + span, bg));
                    }
                }
            }

            if selection.is_some_and(|s| s.contains(cell.point)) {
                match &mut selected {
                    Some((l, _, to)) if *l == line && *to == col => *to += span,
                    _ => {
                        if let Some((l, from, to)) = selected.take() {
                            fill(l, from, to, &selection_color);
                        }
                        selected = Some((line, col, col + span));
                    }
                }
            }

            let style = Style {
                fg,
                font: cell.flags.contains(Flags::BOLD) as usize
                    + 2 * cell.flags.contains(Flags::ITALIC) as usize,
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
            let c = if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() { ' ' } else { cell.c };
            let marks = cell.zerowidth().unwrap_or_default();
            if c == ' ' && marks.is_empty() && !style.underline && !style.strike {
                // Blanks inside a run keep it going; others need no drawing.
                if let Some((l, _, to, s, text)) = runs.last_mut()
                    && *l == line
                    && *to == col
                    && s.font == style.font
                    && !s.underline
                    && !s.strike
                    && text.is_ascii()
                {
                    text.push(' ');
                    *to += 1;
                }
                continue;
            }
            match runs.last_mut() {
                // Only ASCII is sure to advance by one column in any font.
                Some((l, _, to, s, text))
                    if *l == line
                        && *to == col
                        && *s == style
                        && c.is_ascii()
                        && marks.is_empty()
                        && text.is_ascii() =>
                {
                    text.push(c);
                    *to += 1;
                }
                _ => {
                    let mut text = c.to_string();
                    text.extend(marks);
                    runs.push((line, col, col + span, style, text));
                }
            }
        }
        let lines = term.screen_lines();
        drop(term);

        if let Some((l, from, to, color)) = background {
            fill(l, from, to, &rgba(color));
        }
        if let Some((l, from, to)) = selected {
            fill(l, from, to, &selection_color);
        }
        for (line, from, to) in found {
            if (0..lines as i32).contains(&(line + offset)) {
                fill(line + offset, from, to, &FOUND);
            }
        }

        let layouts = self.imp().layouts.borrow();
        let text_at = |col: usize, line: i32, font: usize, text: &str, color: &gdk::RGBA| {
            let layout = &layouts[font];
            layout.set_text(text);
            let baseline = layout.baseline() as f32 / pango::SCALE as f32;
            let y = PAD + line as f32 * m.height + m.ascent - baseline;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(PAD + col as f32 * m.width, y));
            snapshot.append_layout(layout, color);
            snapshot.restore();
        };
        for (line, from, to, style, text) in &runs {
            let color = rgba(style.fg);
            text_at(*from, *line, style.font, text.trim_end(), &color);
            let y = PAD + *line as f32 * m.height;
            let width = left(*to) - left(*from);
            if style.underline {
                snapshot.append_color(&color, &rect(left(*from), y + m.ascent + 2., width, 1.));
            }
            if style.strike {
                snapshot.append_color(&color, &rect(left(*from), y + m.ascent * 0.7, width, 1.));
            }
        }

        if let Some(link) = &*self.imp().link.borrow() {
            for (line, from, to) in &link.spans {
                let y = PAD + (line + offset) as f32 * m.height + m.ascent + 2.;
                let width = left(*to) - left(*from);
                snapshot.append_color(&rgba(palette.fg), &rect(left(*from), y, width, 1.));
            }
        }

        let line = cursor.point.line.0 + offset;
        if line < 0 || line >= lines as i32 || cursor.shape == CursorShape::Hidden {
            return;
        }
        let col = cursor.point.column.0;
        let (x, y) = (left(col), PAD + line as f32 * m.height);
        let width = left(col + 1) - x;
        let color = rgba(palette.fg);
        let outline = |w: f32| {
            snapshot.append_color(&color, &rect(x, y, width, w));
            snapshot.append_color(&color, &rect(x, y + m.height - w, width, w));
            snapshot.append_color(&color, &rect(x, y, w, m.height));
            snapshot.append_color(&color, &rect(x + width - w, y, w, m.height));
        };
        match cursor.shape {
            _ if !focused => outline(1.),
            CursorShape::Beam => snapshot.append_color(&color, &rect(x, y, 2., m.height)),
            CursorShape::Underline => {
                snapshot.append_color(&color, &rect(x, y + m.height - 2., width, 2.))
            }
            CursorShape::HollowBlock => outline(1.),
            _ => (),
        }

        // Accent or input method text not confirmed yet.
        let preedit = self.imp().preedit.borrow();
        if !preedit.is_empty() {
            let end = col + preedit.chars().count();
            fill(line, col, end, &rgba(default_bg));
            text_at(col, line, 0, &preedit, &color);
            snapshot.append_color(&color, &rect(x, y + m.height - 1., left(end) - x, 1.));
        }
        self.imp().im.set_cursor_location(&gdk::Rectangle::new(
            x as i32,
            y as i32,
            width as i32,
            m.height as i32,
        ));
    }
}

/// Select a match and bring it into view.
fn select<T: EventListener>(term: &mut Term<T>, found: &Match) {
    let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
    selection.update(*found.end(), Side::Right);
    term.selection = Some(selection);
    let line = found.start().line.0;
    let offset = term.grid().display_offset() as i32;
    let lines = term.screen_lines() as i32;
    // With some context around when it must scroll.
    if !(0..lines).contains(&(line + offset)) {
        term.scroll_display(Scroll::Delta(lines / 2 - line - offset));
    }
}

/// Shells that take a paste as such wait for Enter; the others run it line by line. Programs
/// that take the whole screen are not shells.
fn runs_at_once(text: &str, mode: TermMode) -> bool {
    text.contains(['\n', '\r']) && !mode.intersects(TermMode::BRACKETED_PASTE | TermMode::ALT_SCREEN)
}

/// What would hide part of the text, made visible.
fn visible(c: char) -> char {
    match c {
        '\n' | '\t' => c,
        '\r' => '\n',
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => '�',
        c if c.is_control() => '�',
        c => c,
    }
}

fn is_ctrl(key: gdk::Key) -> bool {
    matches!(key, gdk::Key::Control_L | gdk::Key::Control_R)
}

fn rgba(c: Rgb) -> gdk::RGBA {
    gdk::RGBA::new(c.r as f32 / 255., c.g as f32 / 255., c.b as f32 / 255., 1.)
}
