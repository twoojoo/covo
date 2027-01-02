//! Two fingers sideways on the sidebar go to the next or previous project. The contents
//! follow the fingers, then those of the other project take their place.

use std::cell::{Cell, OnceCell, RefCell};

use adw::subclass::prelude::*;
use gtk::{gdk, graphene};

use super::*;

/// How far the fingers go before it is clear which way, and to change project.
const UNSURE: f64 = 8.;
const ENOUGH: f64 = 70.;
/// Where there is nothing to go to, the contents give way this much at most.
const GIVE: f64 = 24.;

/// Two fingers on the touchpad, from when they start moving to when they leave.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Swipe {
    #[default]
    None,
    /// Not clear yet whether it is a scroll.
    Unsure(f64, f64),
    Scroll,
    Sideways(f64),
    /// Each swipe changes project once.
    Done,
}

impl Swipe {
    fn moved(self, dx: f64, dy: f64) -> Self {
        match self {
            Self::None => Self::Unsure(0., 0.).moved(dx, dy),
            Self::Unsure(x, y) => {
                let (x, y) = (x + dx, y + dy);
                if x.hypot(y) < UNSURE {
                    Self::Unsure(x, y)
                } else if x.abs() > y.abs() * 1.5 {
                    Self::Sideways(x)
                } else {
                    Self::Scroll
                }
            }
            Self::Sideways(x) => Self::Sideways(x + dx),
            Self::Scroll | Self::Done => self,
        }
    }
}

/// Where the contents are while the fingers are at `x`.
fn follow(x: f64, somewhere: bool) -> f64 {
    if somewhere { -x } else { -x.signum() * GIVE * (1. - (-x.abs() / 80.).exp()) }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Slide {
        pub child: OnceCell<gtk::Widget>,
        /// How far to the right of its place the child is drawn.
        pub offset: Cell<f64>,
        /// What was there before, and on which side of the child it is: -1 is left.
        pub old: RefCell<Option<(gdk::Paintable, f64)>>,
        pub animation: OnceCell<adw::TimedAnimation>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Slide {
        const NAME: &'static str = "CovoSlide";
        type Type = super::Slide;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Slide {
        fn dispose(&self) {
            if let Some(child) = self.child.get() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Slide {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(child) = self.child.get() else { return };
            let widget = self.obj();
            let (width, offset) = (f64::from(widget.width()), self.offset.get());
            snapshot.save();
            snapshot.translate(&graphene::Point::new(offset.round() as f32, 0.));
            widget.snapshot_child(child, snapshot);
            if let Some((old, side)) = &*self.old.borrow() {
                snapshot.translate(&graphene::Point::new((side * width) as f32, 0.));
                old.snapshot(
                    snapshot,
                    f64::from(old.intrinsic_width()),
                    f64::from(old.intrinsic_height()),
                );
            }
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    /// Shows its only child, which can slide sideways.
    pub struct Slide(ObjectSubclass<imp::Slide>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Slide {
    pub(super) fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let slide: Self = glib::Object::new();
        slide.set_overflow(gtk::Overflow::Hidden);
        child.set_parent(&slide);
        let _ = slide.imp().child.set(child.clone().upcast());
        slide
    }

    fn animation(&self) -> &adw::TimedAnimation {
        self.imp().animation.get_or_init(|| {
            let slide = self.downgrade();
            let target = adw::CallbackAnimationTarget::new(move |value| {
                if let Some(slide) = slide.upgrade() {
                    slide.move_to(value);
                }
            });
            let animation = adw::TimedAnimation::new(self, 0., 0., 220, target);
            let slide = self.downgrade();
            animation.connect_done(move |_| {
                if let Some(slide) = slide.upgrade() {
                    slide.imp().old.take();
                    slide.queue_draw();
                }
            });
            animation
        })
    }

    fn move_to(&self, offset: f64) {
        self.imp().offset.set(offset);
        self.queue_draw();
    }

    /// Bring the child to its place.
    fn settle(&self) {
        let animation = self.animation();
        animation.set_value_from(self.imp().offset.get());
        animation.play();
    }

    /// Let `change` change the child, which then comes in from a side: 1 is right.
    fn replace(&self, side: f64, change: impl FnOnce()) {
        let imp = self.imp();
        let old = imp.child.get().map(|c| gtk::WidgetPaintable::new(Some(c)).current_image());
        change();
        imp.old.replace(old.map(|old| (old, -side)));
        self.move_to(imp.offset.get() + side * f64::from(self.width()));
        self.settle();
    }
}

impl Covo {
    pub(super) fn setup_swipe(self: &Rc<Self>, area: &impl IsA<gtk::Widget>) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        // Before the lists, or they would scroll along.
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let swipe = Rc::new(Cell::new(Swipe::None));
        let (covo, state) = (Rc::downgrade(self), swipe.clone());
        scroll.connect_scroll(move |scroll, dx, dy| {
            let Some(covo) = covo.upgrade() else { return glib::Propagation::Proceed };
            // Not the wheel of a mouse.
            if scroll.unit() != gdk::ScrollUnit::Surface || covo.state.borrow().projects.is_empty() {
                return glib::Propagation::Proceed;
            }
            let before = state.get();
            let mut now = before.moved(dx, dy);
            if let Swipe::Sideways(x) = now {
                if !matches!(before, Swipe::Sideways(_)) {
                    // The previous swipe may still be settling.
                    covo.slide.animation().skip();
                }
                let by = if x > 0. { 1 } else { -1 };
                let next = covo.neighbour(by);
                covo.slide.move_to(follow(x, next.is_some()));
                if let Some(next) = next.filter(|_| x.abs() >= ENOUGH) {
                    covo.slide.replace(by as f64, || covo.show_project(next));
                    now = Swipe::Done;
                }
            }
            state.set(now);
            match now {
                Swipe::Sideways(_) | Swipe::Done => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            }
        });
        let covo = Rc::downgrade(self);
        scroll.connect_scroll_end(move |_| {
            let last = swipe.take();
            if let (Some(covo), Swipe::Sideways(_)) = (covo.upgrade(), last) {
                covo.slide.settle();
            }
        });
        area.add_controller(scroll);
    }

    /// The project before or after the one in view, as listed in the selector. Unlike with
    /// the keys, the last is not followed by the first: what moves shows an order.
    fn neighbour(&self, by: isize) -> Option<Option<u64>> {
        let projects = self.projects();
        let at = projects.iter().position(|p| *p == self.project.get())?;
        projects.get(at.checked_add_signed(by)?).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swipes_and_scrolls() {
        let moved = |steps: &[(f64, f64)]| {
            steps.iter().fold(Swipe::None, |swipe, (dx, dy)| swipe.moved(*dx, *dy))
        };
        assert_eq!(moved(&[(3., 0.), (2., 1.)]), Swipe::Unsure(5., 1.));
        assert_eq!(moved(&[(6., 1.), (6., 1.), (10., 30.)]), Swipe::Sideways(22.));
        assert_eq!(moved(&[(-6., 1.), (-6., 1.)]), Swipe::Sideways(-12.));
        // A scroll stays one, even if the fingers then go sideways.
        assert_eq!(moved(&[(2., 9.), (90., 0.)]), Swipe::Scroll);
        // Diagonal: most likely a scroll.
        assert_eq!(moved(&[(8., 7.)]), Swipe::Scroll);
        assert_eq!(Swipe::Done.moved(200., 0.), Swipe::Done);
    }

    #[test]
    fn gives_way_at_the_ends() {
        assert_eq!(follow(30., true), -30.);
        assert!(follow(30., false) < 0. && follow(-30., false) > 0.);
        assert!(follow(1000., false).abs() <= GIVE);
    }
}
