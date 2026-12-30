mod find;
mod keys;
mod remote;
mod summon;
mod switcher;
mod view;
mod window;

use adw::prelude::*;
use gtk::{gio, glib};

pub const APP_ID: &str = "dev.covo.Covo";

fn main() -> glib::ExitCode {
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
