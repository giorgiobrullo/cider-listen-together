mod model;
mod settings;
mod ui;

use adw::prelude::*;
use gtk::glib;

pub const APP_ID: &str = "io.github.giorgiobrullo.CiderTogether";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| ui::load_css());
    app.connect_activate(|app| match app.active_window() {
        Some(window) => window.present(),
        None => ui::App::start(app),
    });
    app.run()
}
