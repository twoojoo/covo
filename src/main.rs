mod find;
mod keys;
mod open;
mod remote;
mod summon;
mod switcher;
mod view;
mod window;

use adw::prelude::*;
use covo_core::APP_ID;
use gtk::{gio, glib};

fn main() -> glib::ExitCode {
    // Without starting GTK: it may run over ssh, where there is no desktop.
    if let Some(code) = covo_core::cli::run(std::env::args_os().skip(1).collect()) {
        return code.into();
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
        match line.arguments().get(1) {
            Some(arg) if arg == "--new-tab" => app.activate_action("new-tab", None),
            Some(folder) => {
                // That of who ran the command, which may not be this process.
                let folder = line.cwd().unwrap_or_default().join(folder);
                let folder = folder.to_string_lossy().into_owned();
                app.activate_action("new-tab-in", Some(&folder.to_variant()));
            }
            None => app.activate(),
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}
