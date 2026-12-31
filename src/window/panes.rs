//! One terminal in view, or two side by side. The one in front has the keyboard, and is the
//! one that the header and the keys are about.

use super::*;

/// What is in view in a project.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Shown {
    pub front: Option<u64>,
    /// The other one, if there are two.
    pub other: Option<u64>,
    /// The one in front is on the right, or below.
    second: bool,
    /// One above the other.
    vertical: bool,
}

impl Shown {
    pub fn has(&self, id: u64) -> bool {
        [self.front, self.other].contains(&Some(id))
    }

    /// Put in front this one, in place of the one that was. `here` tells which can stay.
    fn bring(self, id: Option<u64>, here: impl Fn(u64) -> bool) -> Self {
        let front = self.front.filter(|f| here(*f));
        let other = self.other.filter(|o| here(*o));
        if id.is_some() && id == other && front.is_some() {
            return Self { front: id, other: front, second: !self.second, ..self };
        }
        let other = other.filter(|o| Some(*o) != id);
        Self { front: id, other, second: self.second && other.is_some(), ..self }
    }

    /// Put this one next to the one in front, and in front itself.
    fn beside(self, id: u64, vertical: bool) -> Self {
        if self.front.is_none() || self.front == Some(id) {
            return Self { front: Some(id), ..self };
        }
        let second = self.other.is_none() || !self.second;
        Self { front: Some(id), other: self.front, second, vertical }
    }

    fn alone(self) -> Self {
        Self { front: self.front, ..Self::default() }
    }
}

pub(super) struct Panes {
    pub paned: gtk::Paned,
    /// Pages of all the terminals are in either.
    first: gtk::Stack,
    second: gtk::Stack,
    /// The focus moves by itself while pages do.
    moving: Cell<bool>,
}

impl Panes {
    pub fn new(empty: &impl IsA<gtk::Widget>) -> Self {
        let (first, second) = (gtk::Stack::new(), gtk::Stack::new());
        first.add_named(empty, Some("empty"));
        second.set_visible(false);
        let paned = gtk::Paned::builder()
            .start_child(&first)
            .end_child(&second)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .build();
        Self { paned, first, second, moving: Cell::default() }
    }

    pub fn add(&self, page: &gtk::Box) {
        page.add_css_class("pane");
        self.first.add_child(page);
    }

    pub fn remove(&self, page: &gtk::Box) {
        for stack in [&self.first, &self.second] {
            if page.parent().as_ref() == Some(stack.upcast_ref()) {
                stack.remove(page);
            }
        }
    }

    fn show(&self, shown: Shown, front: Option<&gtk::Box>, other: Option<&gtk::Box>) {
        self.moving.set(true);
        let (first, second) = if shown.second { (other, front) } else { (front, other) };
        for (stack, page) in [(&self.first, first), (&self.second, second)] {
            let Some(page) = page else { continue };
            if page.parent().as_ref() != Some(stack.upcast_ref()) {
                self.remove(page);
                stack.add_child(page);
            }
            stack.set_visible_child(page);
        }
        if first.is_none() {
            self.first.set_visible_child_name("empty");
        }
        let split = other.is_some();
        if let Some(front) = front {
            front.add_css_class("active");
        }
        if let Some(other) = other {
            other.remove_css_class("active");
        }
        let orientation = match shown.vertical {
            true => gtk::Orientation::Vertical,
            false => gtk::Orientation::Horizontal,
        };
        if split && (!self.second.is_visible() || self.paned.orientation() != orientation) {
            self.paned.set_orientation(orientation);
            // In the middle, once laid out: until then it would be scaled from the size it had
            // in the other direction.
            let laid_out = Cell::new(false);
            self.paned.add_tick_callback(move |paned, _| {
                if !laid_out.replace(true) {
                    return glib::ControlFlow::Continue;
                }
                let vertical = paned.orientation() == gtk::Orientation::Vertical;
                paned.set_position(if vertical { paned.height() } else { paned.width() } / 2);
                glib::ControlFlow::Break
            });
        }
        if split {
            self.paned.add_css_class("split");
        } else {
            self.paned.remove_css_class("split");
        }
        self.second.set_visible(split);
        self.moving.set(false);
    }
}

impl Covo {
    pub(super) fn other(&self) -> Option<Rc<Tab>> {
        self.shown.get().other.and_then(|id| self.tab(id))
    }

    /// The terminals in view, the one in front last.
    pub(super) fn visible_tabs(&self) -> Vec<Rc<Tab>> {
        self.other().into_iter().chain(self.selected()).collect()
    }

    /// Go to a terminal of the project in view, better if this one.
    pub(super) fn bring(&self, wanted: Option<u64>) {
        let shown = self.shown.get();
        let here = |id: u64| self.tab(id).is_some_and(|t| self.in_view(&t));
        let candidates = [wanted, shown.front, shown.other];
        let id = candidates.into_iter().flatten().find(|id| here(*id));
        let id = id.or_else(|| self.listed_tabs().first().map(|t| t.id));
        self.set_shown(shown.bring(id, here));
    }

    /// Something in view may have gone.
    pub(super) fn check_shown(&self) {
        let shown = self.shown.get();
        let gone = |id: Option<u64>| {
            id.is_some_and(|id| self.tab(id).is_none_or(|t| !self.in_view(&t)))
        };
        if gone(shown.other) {
            self.bring(shown.front);
        }
    }

    pub(super) fn set_shown(&self, shown: Shown) {
        self.shown.set(shown);
        self.shown_before.borrow_mut().insert(self.project.get(), shown);
        self.show_selected();
    }

    pub(super) fn arrange(&self) {
        let (front, other) = (self.selected(), self.other());
        let page = |tab: &Option<Rc<Tab>>| tab.as_ref().map(|t| t.page.clone());
        self.panes.show(self.shown.get(), page(&front).as_ref(), page(&other).as_ref());
    }

    /// The user went to a terminal with the pointer or the keyboard.
    pub(super) fn focused(&self, id: u64) {
        if !self.panes.moving.get() && self.shown.get().other == Some(id) {
            self.bring(Some(id));
        }
    }

    pub(super) fn focus_other(&self) {
        let other = self.shown.get().other;
        if other.is_some() && self.window.visible_dialog().is_none() {
            self.bring(other);
        }
    }

    /// Open a second terminal next to the one in front. Again, go back to one; or change
    /// direction, if it is not the same.
    pub(super) fn split(self: &Rc<Self>, vertical: bool) {
        let shown = self.shown.get();
        if self.window.visible_dialog().is_some() {
            return;
        }
        if shown.other.is_some() {
            self.set_shown(match shown.vertical == vertical {
                true => shown.alone(),
                false => Shown { vertical, ..shown },
            });
            return;
        }
        let Some(tab) = self.selected() else { return self.open() };
        self.wants_beside.set(Some(vertical));
        let folder = tab.info().folder.clone();
        self.request(Request::Open { folder, project: self.project.get(), text: None });
    }

    pub(super) fn open_beside(self: &Rc<Self>, id: u64) {
        let shown = self.shown.get();
        if shown.front == Some(id) {
            // Next to itself: a new one.
            if shown.other.is_none() {
                self.split(false);
            }
        } else if self.tab(id).is_some_and(|t| self.in_view(&t)) {
            self.set_shown(shown.beside(id, shown.vertical));
        }
    }

    /// The daemon says that this terminal is the one asked for.
    pub(super) fn show_asked(self: &Rc<Self>, id: u64) {
        let here = self.tab(id).is_some_and(|t| self.in_view(&t));
        match self.wants_beside.take().filter(|_| here) {
            Some(vertical) => self.set_shown(self.shown.get().beside(id, vertical)),
            None => self.show_tab(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(_: u64) -> bool {
        true
    }

    #[test]
    fn sides() {
        let one = Shown::default().bring(Some(1), all);
        let two = one.beside(2, false);
        assert_eq!(two, Shown { front: Some(2), other: Some(1), second: true, vertical: false });
        // Going to the other one moves nothing.
        let back = two.bring(Some(1), all);
        assert_eq!(back, Shown { front: Some(1), other: Some(2), second: false, vertical: false });
        assert_eq!(back.bring(Some(2), all), two);
        // A third one takes the place of the one in front.
        assert_eq!(two.bring(Some(3), all), Shown { front: Some(3), ..two });
        assert_eq!(back.bring(Some(3), all), Shown { front: Some(3), ..back });
        // Or of the other one.
        let third = two.beside(3, false);
        assert_eq!(third, Shown { front: Some(3), other: Some(2), second: false, vertical: false });
        assert_eq!(two.beside(2, false), two);
        assert_eq!(two.alone(), Shown { front: Some(2), ..Default::default() });
    }

    #[test]
    fn who_is_left_takes_the_room() {
        let two = Shown::default().bring(Some(1), all).beside(2, true);
        let left = two.bring(Some(1), |id| id != 2);
        assert_eq!((left.front, left.other, left.second), (Some(1), None, false));
        let left = two.bring(Some(2), |id| id != 1);
        assert_eq!((left.front, left.other, left.second), (Some(2), None, false));
        let left = two.bring(None, |_| false);
        assert_eq!((left.front, left.other, left.second), (None, None, false));
    }
}
