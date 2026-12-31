mod find;
mod keys;
mod remote;
mod summon;
mod switcher;
mod view;
mod window;

use adw::prelude::*;
use covo_core::APP_ID;
use gtk::{gio, glib};

fn main() -> glib::ExitCode {
    if covo_core::print_version("covo") {
        return glib::ExitCode::SUCCESS;
    }
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.connect_startup(|app| {
        gtk::Window::set_default_icon_name(APP_ID);
        window::Covo::start(app);
    });
    // Runs in the first instance, also when a second one is launched.
    app.connect_command_line(|app, line| {
        if line.arguments().iter().any(|arg| arg == "--new-tab") {
            app.activate_action("new-tab", None);
        } else {
            app.activate();
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}
