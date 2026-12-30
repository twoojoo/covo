//! Type a few letters to reach a terminal, a command or a folder.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, pango};

pub struct Item {
    pub icon: &'static str,
    pub name: String,
    /// Shown below, and searched too.
    pub detail: String,
    pub kind: &'static str,
    pub run: Box<dyn Fn()>,
}

pub fn present(window: &adw::ApplicationWindow, items: Vec<Item>, closed: impl Fn() + 'static) {
    let entry = gtk::SearchEntry::builder()
        .placeholder_text("Terminals, commands and projects")
        .search_delay(0)
        .hexpand(true)
        .margin_top(12)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .build();
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    list.set_selection_mode(gtk::SelectionMode::Browse);
    let none = gtk::Label::builder()
        .label("Nothing found")
        .margin_top(24)
        .margin_bottom(24)
        .css_classes(["dim-label"])
        .build();
    list.set_placeholder(Some(&none));
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&entry);
    content.append(&scroller);
    let dialog = adw::Dialog::builder()
        .title("Go to")
        .content_width(460)
        .content_height(380)
        .child(&content)
        .build();

    let items: Rc<[Item]> = items.into();
    let fill = glib::clone!(
        #[weak]
        list,
        #[strong]
        items,
        move |query: &str| {
            while let Some(row) = list.row_at_index(0) {
                list.remove(&row);
            }
            for index in search(&items, query) {
                let row = row(&items[index]);
                // Its place among all the items.
                row.set_widget_name(&index.to_string());
                list.append(&row);
            }
            list.select_row(list.row_at_index(0).as_ref());
        }
    );
    fill("");
    entry.connect_search_changed(move |entry| fill(&entry.text()));

    list.connect_row_activated(glib::clone!(
        #[weak]
        dialog,
        move |_, row| {
            let item = row.widget_name().parse().ok().and_then(|i: usize| items.get(i));
            dialog.close();
            if let Some(item) = item {
                (item.run)();
            }
        }
    ));
    entry.connect_stop_search(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    // The arrows move in the list while typing goes on.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        list,
        #[weak]
        scroller,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            let selected = list.selected_row();
            let by = match key {
                gdk::Key::Up | gdk::Key::KP_Up => -1,
                gdk::Key::Down | gdk::Key::KP_Down => 1,
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => {
                    if let Some(row) = selected {
                        row.emit_activate();
                    }
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            };
            if let Some(row) = selected.and_then(|r| list.row_at_index(r.index() + by)) {
                list.select_row(Some(&row));
                if let Some(bounds) = row.compute_bounds(&list) {
                    let (top, bottom) = (bounds.y().into(), (bounds.y() + bounds.height()).into());
                    scroller.vadjustment().clamp_page(top, bottom);
                }
            }
            glib::Propagation::Stop
        }
    ));
    entry.add_controller(keys);

    dialog.connect_closed(move |_| closed());
    dialog.present(Some(window));
    dialog.set_focus(Some(&entry));
}

/// Items with all the words, those with the words in the name first.
fn search(items: &[Item], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let has_all = |text: &str| query.split_whitespace().all(|word| text.contains(word));
    let mut found: Vec<_> = (0..items.len())
        .filter_map(|i| {
            let name = items[i].name.to_lowercase();
            let rank = if name.starts_with(query.trim()) {
                0
            } else if has_all(&name) {
                1
            } else if has_all(&format!("{name} {}", items[i].detail.to_lowercase())) {
                2
            } else {
                return None;
            };
            Some((rank, i))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, i)| i).collect()
}

fn row(item: &Item) -> gtk::ListBoxRow {
    let label = |text: &str, classes: &[&str]| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(classes.to_vec())
            .build()
    };
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.append(&label(&item.name, &[]));
    if !item.detail.is_empty() {
        text.append(&label(&item.detail, &["caption", "dim-label"]));
    }
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.add_css_class("terminal-row");
    content.append(&gtk::Image::from_icon_name(item.icon));
    content.append(&text);
    content.append(&label(item.kind, &["caption", "dim-label"]));
    gtk::ListBoxRow::builder().child(&content).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_first() {
        let item = |name: &str, detail: &str| Item {
            icon: "",
            name: name.into(),
            detail: detail.into(),
            kind: "",
            run: Box::new(|| ()),
        };
        let items = [
            item("logs", "~/dev/api"),
            item("Shop DB DEV", "kubectl"),
            item("dev server", "npm"),
            item("Terminal", "~"),
        ];
        assert_eq!(search(&items, ""), [0, 1, 2, 3]);
        assert_eq!(search(&items, "Dev"), [2, 1, 0]);
        assert_eq!(search(&items, "dev shop "), [1]);
        assert_eq!(search(&items, "db kube"), [1]);
        assert!(search(&items, "nope").is_empty());
    }
}
