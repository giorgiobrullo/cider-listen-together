//! The window. Every event goes through `App::handle`, which updates the
//! model and then draws it.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use adw::prelude::*;
use cider_core::ffi::{CoreError, Participant, Session, TrackInfo};
use cider_core::network::RoomCode;
use gtk::{gdk, gio, glib};

use crate::model::{clean_code, format_code, format_time, Callback, Event, Model, View};
use crate::settings::Settings;
use crate::APP_ID;

const WEBSITE: &str = "https://github.com/giorgiobrullo/cider-listen-together";

const ENTER_CODE: &str = "Enter the 8 letters and numbers of the room code";
const WRONG_CODE: &str = "Not a room code. They never contain 0, 1, 2, 5, I, L, O, S or Z.";

type RoomChange = Box<dyn FnOnce(&Session) + Send>;

pub fn load_css() {
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// An image from the web, or a note while there is none
struct Artwork {
    root: gtk::Overlay,
    picture: gtk::Picture,
    url: RefCell<String>,
}

impl Artwork {
    fn new(size: i32, class: &str) -> Rc<Self> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .build();
        // The overlay is as large as the note, whatever size the picture has
        let note = gtk::Image::builder()
            .icon_name("folder-music-symbolic")
            .pixel_size(size / 4)
            .width_request(size)
            .height_request(size)
            .css_classes(["dim-label"])
            .build();
        let root = gtk::Overlay::builder()
            .child(&note)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .overflow(gtk::Overflow::Hidden)
            .css_classes([class])
            .build();
        root.add_overlay(&picture);
        Rc::new(Self {
            root,
            picture,
            url: RefCell::default(),
        })
    }

    fn show(self: &Rc<Self>, url: &str) {
        if *self.url.borrow() == url {
            return;
        }
        self.url.replace(url.into());
        self.picture.set_paintable(gdk::Paintable::NONE);
        if !url.starts_with("http") {
            return;
        }
        let (this, url) = (Rc::downgrade(self), url.to_string());
        glib::spawn_future_local(async move {
            let address = url.clone();
            let data = gio::spawn_blocking(move || download(&address)).await;
            let texture = match data {
                Ok(Ok(data)) => gdk::Texture::from_bytes(&glib::Bytes::from_owned(data)),
                _ => return,
            };
            // The track may have changed in the meantime
            if let (Some(this), Ok(texture)) = (this.upgrade(), texture) {
                if *this.url.borrow() == url {
                    this.picture.set_paintable(Some(&texture));
                }
            }
        });
    }
}

fn download(url: &str) -> reqwest::Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?;
    let response = client.get(url).send()?.error_for_status()?;
    Ok(response.bytes()?.into())
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(classes)
        .justify(gtk::Justification::Center)
        .wrap(true)
        .build()
}

fn one_line(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(classes)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build()
}

fn column(spacing: i32, children: &[&gtk::Widget]) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    for child in children {
        column.append(*child);
    }
    column
}

fn button(text: &str, classes: &[&str]) -> gtk::Button {
    gtk::Button::builder()
        .label(text)
        .css_classes(classes)
        .halign(gtk::Align::Center)
        .width_request(260)
        .build()
}

fn icon_button(icon: &str, name: &str, classes: &[&str]) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(name)
        .css_classes(classes)
        .valign(gtk::Align::Center)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

/// Artwork, title, artist and progress; on the home page and in the room
struct Player {
    root: gtk::Box,
    artwork: Rc<Artwork>,
    title: gtk::Label,
    artist: gtk::Label,
    times: gtk::Box,
    bar: gtk::ProgressBar,
    position: gtk::Label,
    duration: gtk::Label,
}

impl Player {
    fn new() -> Self {
        let artwork = Artwork::new(200, "artwork");
        let title = one_line("", &["title-3"]);
        let artist = one_line("", &["dim-label"]);
        let bar = gtk::ProgressBar::builder()
            .css_classes(["track-progress"])
            .build();
        let position = one_line("", &["caption", "dim-label", "numeric"]);
        let duration = one_line("", &["caption", "dim-label", "numeric"]);
        position.set_hexpand(true);
        position.set_halign(gtk::Align::Start);
        let labels = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        labels.append(&position);
        labels.append(&duration);
        let times = column(4, &[bar.upcast_ref(), labels.upcast_ref()]);
        let root = column(
            6,
            &[
                artwork.root.upcast_ref(),
                title.upcast_ref(),
                artist.upcast_ref(),
                times.upcast_ref(),
            ],
        );
        title.set_margin_top(8);
        Self {
            root,
            artwork,
            title,
            artist,
            times,
            bar,
            position,
            duration,
        }
    }

    fn draw(&self, model: &Model) {
        let track = model.track();
        self.times.set_visible(track.is_some());
        self.artwork
            .show(track.map_or("", |t| t.artwork_url.as_str()));
        match track {
            Some(track) => {
                self.title.set_label(&track.name);
                self.artist.set_label(&track.artist);
            }
            None => {
                self.title.set_label("Not Playing");
                self.artist
                    .set_label(match model.in_room() && !model.is_host() {
                        true => "Waiting for the host…",
                        false => "Play something in Cider",
                    });
            }
        }
        self.draw_progress(model);
    }

    fn draw_progress(&self, model: &Model) {
        let Some(track) = model.track() else { return };
        let position = model.progress.position(track.duration_ms);
        let fraction = position as f64 / track.duration_ms.max(1) as f64;
        self.bar.set_fraction(fraction);
        self.position.set_label(&format_time(position));
        self.duration.set_label(&format_time(track.duration_ms));
    }
}

struct Widgets {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    pages: gtk::Stack,
    status: gtk::Label,
    banner: adw::Banner,
    leave: gtk::Button,
    // Connecting to Cider
    connect_title: gtk::Label,
    connect_text: gtk::Label,
    connect: gtk::Button,
    connect_token: gtk::Button,
    connect_error: gtk::Label,
    connect_spinner: gtk::Spinner,
    token: adw::PasswordEntryRow,
    names: [adw::EntryRow; 2],
    // Home
    home_player: Player,
    create: gtk::Button,
    join: gtk::Button,
    // Joining
    join_title: gtk::Label,
    join_text: gtk::Label,
    join_spinner: gtk::Spinner,
    retry: gtk::Button,
    cancel: gtk::Button,
    // Room
    code: gtk::Button,
    room_player: Player,
    controls: gtk::Box,
    previous: gtk::Button,
    play: gtk::Button,
    next: gtk::Button,
    people_title: gtk::Label,
    people: gtk::FlowBox,
    queue_title: gtk::Label,
    queue: gtk::ListBox,
}

pub struct App {
    session: Arc<Session>,
    /// Room changes run here, one after the other
    changes: mpsc::Sender<RoomChange>,
    events: async_channel::Sender<Event>,
    model: RefCell<Model>,
    settings: RefCell<Settings>,
    settings_path: PathBuf,
    inhibited: Cell<u32>,
    /// What the lists show, so that they are only rebuilt when it changes
    shown_people: RefCell<Vec<(String, String, bool, bool)>>,
    shown_queue: RefCell<Vec<(String, String)>>,
    ui: Widgets,
}

impl App {
    pub fn start(application: &adw::Application) {
        let (events, received) = async_channel::unbounded();
        let settings_path = Settings::path();
        let settings = Settings::load(&settings_path);

        let session = Arc::new(Session::new());
        session.set_callback(Box::new(Callback(events.clone())));
        if !settings.token.is_empty() {
            session.set_cider_token(Some(settings.token.clone()));
        }

        let (changes, asked) = mpsc::channel::<RoomChange>();
        let worker = session.clone();
        std::thread::spawn(move || {
            for change in asked {
                change(&worker);
            }
        });

        let app = Rc::new(Self {
            session,
            changes,
            events,
            model: RefCell::default(),
            settings: RefCell::new(settings),
            settings_path,
            inhibited: Cell::new(0),
            shown_people: RefCell::default(),
            shown_queue: RefCell::default(),
            ui: build(application),
        });
        app.connect_widgets();
        app.add_actions(application);
        app.draw();
        app.ui.window.present();

        let this = app.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = received.recv().await {
                this.handle(event);
            }
        });
        app.start_polling();
        app.check_cider(false);
    }

    fn handle(self: &Rc<Self>, event: Event) {
        let granted = match &event {
            Event::Token(Ok(token)) => Some(token.clone()),
            _ => None,
        };
        let message = self.model.borrow_mut().apply(event);
        self.draw();
        if let Some(message) = message {
            let dialog = adw::AlertDialog::new(Some("Listen Together"), Some(&message));
            dialog.add_response("ok", "OK");
            dialog.set_default_response(Some("ok"));
            dialog.present(Some(&self.ui.window));
            // Changing the page takes the focus away, and Enter would do nothing
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                dialog.child_focus(gtk::DirectionType::TabForward);
            });
        }
        if let Some(token) = granted {
            self.ui.token.set_text(&token);
            self.check_cider(true);
        }
    }

    // Talking to the core. Its calls block, so they never run in this thread.

    fn ask(&self, call: impl FnOnce(&Session) -> Event + Send + 'static) {
        let (session, events) = (self.session.clone(), self.events.clone());
        gio::spawn_blocking(move || {
            let _ = events.send_blocking(call(&session));
        });
    }

    fn control(&self, call: impl FnOnce(&Session) -> Result<(), CoreError> + Send + 'static) {
        let session = self.session.clone();
        gio::spawn_blocking(move || {
            let _ = call(&session);
        });
    }

    fn change_room(&self, change: impl FnOnce(&Session) -> Option<Event> + Send + 'static) {
        let events = self.events.clone();
        let _ = self.changes.send(Box::new(move |session| {
            if let Some(event) = change(session) {
                let _ = events.send_blocking(event);
            }
        }));
    }

    fn check_cider(self: &Rc<Self>, show_error: bool) {
        {
            let mut model = self.model.borrow_mut();
            if model.checking {
                return;
            }
            model.checking = true;
            model.connection_error = None;
        }
        self.draw();
        self.ask(move |session| Event::Checked {
            result: session.check_cider_connection(),
            show_error,
        });
    }

    fn request_access(self: &Rc<Self>) {
        {
            let mut model = self.model.borrow_mut();
            model.requesting_access = true;
            model.connection_error = None;
        }
        self.draw();
        self.ask(|session| Event::Token(session.request_cider_token()));
    }

    fn start_polling(self: &Rc<Self>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            loop {
                if this.model.borrow().polls() {
                    let session = this.session.clone();
                    let answer = gio::spawn_blocking(move || session.get_playback_state()).await;
                    if let Ok(answer) = answer {
                        this.handle(Event::Polled(answer));
                    }
                    let delay = this.model.borrow().poll_delay();
                    glib::timeout_future(delay).await;
                } else {
                    glib::timeout_future(Duration::from_millis(500)).await;
                }
            }
        });
        let this = self.clone();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let model = this.model.borrow();
            match model.view {
                View::Room => this.ui.room_player.draw_progress(&model),
                _ => this.ui.home_player.draw_progress(&model),
            }
            glib::ControlFlow::Continue
        });
    }

    fn create_room(self: &Rc<Self>) {
        self.model.borrow_mut().creating();
        self.draw();
        let name = self.settings.borrow().name();
        self.change_room(move |session| Some(Event::Created(session.create_room(name))));
    }

    fn join_room(self: &Rc<Self>, code: String) {
        let attempt = self.model.borrow_mut().joining(code.clone());
        self.draw();
        let name = self.settings.borrow().name();
        self.change_room(move |session| {
            let error = session.join_room(code, name).err()?;
            Some(Event::JoinFailed { attempt, error })
        });
    }

    fn leave_room(self: &Rc<Self>) {
        self.model.borrow_mut().reset_room();
        self.draw();
        self.change_room(|session| {
            // Fails if the room has just ended, which is fine
            let _ = session.leave_room();
            None
        });
    }

    fn save_settings(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        if let Err(e) = self.settings.borrow().save(&self.settings_path) {
            eprintln!("could not save the settings: {e}");
        }
    }

    // Widgets

    fn connect_widgets(self: &Rc<Self>) {
        let ui = &self.ui;
        self.on_click(&ui.connect, |app| app.request_access());
        self.on_click(&ui.connect_token, |app| app.check_cider(true));
        self.on_click(&ui.create, |app| app.create_room());
        self.on_click(&ui.join, |app| app.ask_for_code());
        self.on_click(&ui.cancel, |app| app.leave_room());
        self.on_click(&ui.leave, |app| app.leave_room());
        self.on_click(&ui.retry, |app| {
            let code = app.model.borrow().joining_code.clone();
            if let Some(code) = code {
                app.join_room(code);
            }
        });
        self.on_click(&ui.previous, |app| app.control(Session::sync_previous));
        self.on_click(&ui.next, |app| app.control(Session::sync_next));
        self.on_click(&ui.play, |app| match app.model.borrow().playing {
            true => app.control(Session::sync_pause),
            false => app.control(Session::sync_play),
        });
        self.on_click(&ui.code, |app| {
            let code = app
                .model
                .borrow()
                .room
                .as_ref()
                .map(|r| format_code(&r.room_code));
            if let Some(code) = code {
                app.ui.window.clipboard().set_text(&code);
                app.ui.toasts.add_toast(adw::Toast::new("Room code copied"));
            }
        });
        let this = Rc::downgrade(self);
        ui.banner.connect_button_clicked(move |_| {
            if let Some(app) = this.upgrade() {
                app.check_cider(true);
            }
        });

        let settings = self.settings.borrow().clone();
        ui.token.set_text(&settings.token);
        let this = Rc::downgrade(self);
        ui.token.connect_changed(move |row| {
            let Some(app) = this.upgrade() else { return };
            let token = row.text().trim().to_string();
            app.session
                .set_cider_token(Some(token.clone()).filter(|t| !t.is_empty()));
            app.save_settings(|s| s.token = token);
        });
        for (i, row) in ui.names.iter().enumerate() {
            row.set_text(&settings.display_name);
            let this = Rc::downgrade(self);
            row.connect_changed(move |row| {
                let Some(app) = this.upgrade() else { return };
                let name = row.text().to_string();
                let other = &app.ui.names[1 - i];
                if other.text() != name {
                    other.set_text(&name);
                }
                if app.settings.borrow().display_name != name {
                    app.save_settings(|s| s.display_name = name);
                }
            });
        }

        // Tell the others right away instead of letting them time out
        let session = self.session.clone();
        ui.window.connect_close_request(move |window| {
            window.set_visible(false);
            if session.is_in_room() && session.leave_room().is_ok() {
                std::thread::sleep(Duration::from_millis(300));
            }
            glib::Propagation::Proceed
        });
    }

    fn on_click(self: &Rc<Self>, button: &gtk::Button, action: impl Fn(&Rc<Self>) + 'static) {
        let this = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(app) = this.upgrade() {
                action(&app);
            }
        });
    }

    fn add_actions(self: &Rc<Self>, application: &adw::Application) {
        let add = |name: &str, keys: &[&str], run: fn(&Rc<Self>)| {
            let action = gio::SimpleAction::new(name, None);
            let this = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(app) = this.upgrade() {
                    run(&app);
                }
            });
            application.add_action(&action);
            application.set_accels_for_action(&format!("app.{name}"), keys);
        };
        add("create", &["<Control>n"], |app| {
            if app.can_start_room() {
                app.create_room();
            }
        });
        add("join", &["<Control>j"], |app| {
            if app.can_start_room() {
                app.ask_for_code();
            }
        });
        add("leave", &["<Control><Shift>l"], |app| {
            if app.model.borrow().in_room() {
                app.leave_room();
            }
        });
        add("token", &[], |app| app.ask_for_token());
        add("about", &[], |app| {
            adw::AboutDialog::builder()
                .application_name("Listen Together")
                .application_icon(APP_ID)
                .version(env!("CARGO_PKG_VERSION"))
                .developer_name("Giorgio Brullo")
                .comments("Listen to music together with friends using Cider")
                .website(WEBSITE)
                .issue_url(format!("{WEBSITE}/issues"))
                .build()
                .present(Some(&app.ui.window));
        });
        add("quit", &["<Control>q"], |app| app.ui.window.close());
    }

    fn can_start_room(&self) -> bool {
        let model = self.model.borrow();
        let asking = self.ui.window.visible_dialog().is_some();
        model.connected && model.view == View::Home && !asking
    }

    fn ask_for_code(self: &Rc<Self>) {
        let entry = gtk::Entry::builder()
            .placeholder_text("XXXX-XXXX")
            .halign(gtk::Align::Center)
            .width_chars(12)
            .css_classes(["monospace"])
            .activates_default(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Room code")]);
        gtk::prelude::EntryExt::set_alignment(&entry, 0.5);
        let dialog = adw::AlertDialog::new(Some("Join a Room"), Some(ENTER_CODE));
        dialog.set_extra_child(Some(&entry));
        dialog.add_responses(&[("cancel", "Cancel"), ("join", "Join")]);
        dialog.set_response_appearance("join", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("join"));
        dialog.set_close_response("cancel");
        dialog.set_response_enabled("join", false);
        dialog.set_focus(Some(&entry));

        let weak = dialog.downgrade();
        entry.connect_changed(move |entry| {
            let code = clean_code(&entry.text());
            let formatted = format_code(&code);
            if entry.text() != formatted {
                // GTK does not allow changing the text while it reports a change
                let entry = entry.clone();
                glib::idle_add_local_once(move || {
                    let formatted = format_code(&clean_code(&entry.text()));
                    if entry.text() != formatted {
                        entry.set_text(&formatted);
                        entry.set_position(-1);
                    }
                });
            }
            if let Some(dialog) = weak.upgrade() {
                let valid = RoomCode::parse(&code).is_some();
                dialog.set_response_enabled("join", valid);
                dialog.set_body(match code.len() == 8 && !valid {
                    true => WRONG_CODE,
                    false => ENTER_CODE,
                });
            }
        });
        let this = Rc::downgrade(self);
        dialog.connect_response(Some("join"), move |_, _| {
            let code = clean_code(&entry.text());
            if let Some(app) = this.upgrade().filter(|_| code.len() == 8) {
                app.join_room(code);
            }
        });
        dialog.present(Some(&self.ui.window));
    }

    fn ask_for_token(self: &Rc<Self>) {
        let row = adw::PasswordEntryRow::builder().title("API token").build();
        row.set_text(&self.settings.borrow().token);
        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.append(&row);
        let dialog = adw::AlertDialog::new(
            Some("Cider API Token"),
            Some("In Cider: Settings → Connectivity → Manage External Application Access"),
        );
        dialog.set_extra_child(Some(&list));
        dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let this = Rc::downgrade(self);
        dialog.connect_response(Some("save"), move |_, _| {
            if let Some(app) = this.upgrade() {
                app.ui.token.set_text(row.text().trim());
                app.check_cider(true);
            }
        });
        dialog.present(Some(&self.ui.window));
    }

    // Drawing

    fn draw(self: &Rc<Self>) {
        let model = self.model.borrow();
        let ui = &self.ui;

        ui.pages.set_visible_child_name(match model.view {
            View::Room => "room",
            View::Home if model.connected => "home",
            View::Home => "connect",
            _ => "joining",
        });
        ui.leave.set_visible(model.in_room());
        ui.banner
            .set_revealed(model.lost && (model.connected || model.in_room()));

        let (text, class) = match (model.connected, model.lost) {
            _ if model.checking && !model.connected => ("Connecting", "dim-label"),
            (_, true) => ("Reconnecting", "warning"),
            (true, _) => ("Connected", "success"),
            (false, _) => ("Not connected", "dim-label"),
        };
        ui.status.set_label(text);
        ui.status.set_css_classes(&["caption", class]);

        let busy = model.checking || model.requesting_access;
        ui.connect_title.set_label(match model.checking {
            true => "Connecting to Cider…",
            false => "Connect to Cider",
        });
        ui.connect_text.set_label(match model.lost {
            true => "Cider was closed or stopped responding. Restart it and reconnect.",
            false => "Make sure Cider is running with API access enabled.",
        });
        ui.connect_spinner.set_visible(busy);
        ui.connect_spinner.set_spinning(busy);
        ui.connect.set_sensitive(!busy);
        ui.connect.set_label(match model.requesting_access {
            true => "Approve in Cider…",
            false => "Connect with Cider",
        });
        ui.connect_token.set_sensitive(!busy);
        ui.token.set_sensitive(!model.requesting_access);
        ui.connect_error
            .set_visible(model.connection_error.is_some());
        ui.connect_error
            .set_label(model.connection_error.as_deref().unwrap_or_default());

        self.draw_joining(&model);
        match model.view {
            View::Room => self.draw_room(&model),
            _ => ui.home_player.draw(&model),
        }
        let in_room = model.in_room();
        drop(model);
        self.keep_awake(in_room);
    }

    fn draw_joining(&self, model: &Model) {
        let ui = &self.ui;
        let code = format_code(model.joining_code.as_deref().unwrap_or_default());
        let (title, text) = match model.view {
            View::Creating => ("Creating Room…", String::new()),
            View::Connecting => ("Connecting…", "Found the room".into()),
            View::JoinTimeout => (
                "Room Not Found",
                format!("No answer from {code}. Check the code and that the host is online."),
            ),
            _ => ("Looking for the Room…", code),
        };
        ui.join_title.set_label(title);
        ui.join_text.set_label(&text);
        let waiting = model.view != View::JoinTimeout;
        ui.join_spinner.set_visible(waiting);
        ui.join_spinner.set_spinning(waiting);
        ui.retry.set_visible(!waiting);
        ui.cancel.set_visible(model.view != View::Creating);
    }

    fn draw_room(self: &Rc<Self>, model: &Model) {
        let ui = &self.ui;
        ui.room_player.draw(model);
        let host = model.is_host();
        ui.controls.set_visible(host);
        let (icon, name) = match model.playing {
            true => ("media-playback-pause-symbolic", "Pause"),
            false => ("media-playback-start-symbolic", "Play"),
        };
        ui.play.set_icon_name(icon);
        ui.play.set_tooltip_text(Some(name));
        ui.play
            .update_property(&[gtk::accessible::Property::Label(name)]);

        let Some(room) = &model.room else { return };
        if let Some(content) = ui.code.child().and_downcast::<adw::ButtonContent>() {
            content.set_label(&format_code(&room.room_code));
        }
        ui.people_title
            .set_label(&format!("Listening ({})", room.participants.len()));
        let people: Vec<_> = room
            .participants
            .iter()
            .map(|p| (p.peer_id.clone(), p.display_name.clone(), p.is_host, host))
            .collect();
        if *self.shown_people.borrow() != people {
            ui.people.remove_all();
            for person in &room.participants {
                ui.people
                    .append(&self.person(person, host && !person.is_host));
            }
            self.shown_people.replace(people);
        }

        ui.queue_title.set_visible(!room.queue.is_empty());
        ui.queue.set_visible(!room.queue.is_empty());
        ui.queue_title
            .set_label(&format!("Up Next ({})", room.queue.len()));
        let queue: Vec<_> = room
            .queue
            .iter()
            .map(|t| (t.song_id.clone(), t.name.clone()))
            .collect();
        if *self.shown_queue.borrow() != queue {
            ui.queue.remove_all();
            for track in room.queue.iter().take(10) {
                ui.queue.append(&queue_row(track));
            }
            self.shown_queue.replace(queue);
        }
    }

    /// The host can click a listener to hand over the room
    fn person(self: &Rc<Self>, person: &Participant, can_be_host: bool) -> gtk::Widget {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.set_halign(gtk::Align::Start);
        content.append(&adw::Avatar::new(24, Some(&person.display_name), true));
        let name = one_line(&person.display_name, &["caption"]);
        name.set_max_width_chars(16);
        content.append(&name);
        if person.is_host {
            let star = gtk::Image::from_icon_name("starred-symbolic");
            star.set_pixel_size(12);
            star.set_tooltip_text(Some("Host"));
            content.append(&star);
        }
        content.add_css_class("person");
        if !can_be_host {
            return content.upcast();
        }

        let make_host = gtk::Button::builder()
            .label("Make Host")
            .css_classes(["flat"])
            .build();
        let popover = gtk::Popover::builder().child(&make_host).build();
        let (this, peer_id) = (Rc::downgrade(self), person.peer_id.clone());
        let weak = popover.downgrade();
        make_host.connect_clicked(move |_| {
            if let Some(popover) = weak.upgrade() {
                popover.popdown();
            }
            if let Some(app) = this.upgrade() {
                let peer_id = peer_id.clone();
                app.change_room(move |session| {
                    session
                        .transfer_host(peer_id)
                        .err()
                        .map(Event::TransferFailed)
                });
            }
        });
        let menu = gtk::MenuButton::builder()
            .child(&content)
            .popover(&popover)
            .has_frame(false)
            .css_classes(["person-menu"])
            .halign(gtk::Align::Start)
            .tooltip_text(format!("Make {} the host", person.display_name))
            .build();
        menu.upcast()
    }

    /// In a room, the computer must not go to sleep by itself
    fn keep_awake(&self, on: bool) {
        let Some(app) = self.ui.window.application() else {
            return;
        };
        match (on, self.inhibited.get()) {
            (true, 0) => self.inhibited.set(app.inhibit(
                Some(&self.ui.window),
                gtk::ApplicationInhibitFlags::SUSPEND,
                Some("Listening together"),
            )),
            (false, cookie) if cookie != 0 => {
                app.uninhibit(cookie);
                self.inhibited.set(0);
            }
            _ => {}
        }
    }
}

fn queue_row(track: &TrackInfo) -> gtk::Box {
    let artwork = Artwork::new(36, "artwork-small");
    artwork.show(&track.artwork_url);
    let title = one_line(&track.name, &[]);
    let artist = one_line(&track.artist, &["caption", "dim-label"]);
    title.set_halign(gtk::Align::Start);
    artist.set_halign(gtk::Align::Start);
    let texts = column(2, &[title.upcast_ref(), artist.upcast_ref()]);
    texts.set_hexpand(true);
    let row = gtk::Box::builder()
        .spacing(10)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(8)
        .margin_end(10)
        .build();
    row.append(&artwork.root);
    row.append(&texts);
    row.append(&one_line(
        &format_time(track.duration_ms),
        &["caption", "dim-label", "numeric"],
    ));
    // The image arrives later and needs its owner until then
    row.connect_destroy(move |_| {
        let _ = &artwork;
    });
    row
}

fn page(content: &gtk::Box) -> gtk::ScrolledWindow {
    content.set_margin_top(20);
    content.set_margin_bottom(24);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_valign(gtk::Align::Center);
    let clamp = adw::Clamp::builder()
        .maximum_size(360)
        .child(content)
        .build();
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build()
}

fn boxed(rows: &[&gtk::Widget]) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk::SelectionMode::None)
        .build();
    for row in rows {
        list.append(*row);
    }
    list
}

fn build(application: &adw::Application) -> Widgets {
    let name_row = || adw::EntryRow::builder().title("Your name").build();
    let names = [name_row(), name_row()];

    // Connecting to Cider
    let connect_title = label("", &["title-2"]);
    let connect_text = label("", &["dim-label"]);
    let connect_spinner = gtk::Spinner::new();
    let connect = button("", &["suggested-action", "pill"]);
    let hint = label(
        "Cider 4 asks you to approve. On older versions, paste a token below.",
        &["caption", "dim-label"],
    );
    let token = adw::PasswordEntryRow::builder().title("API token").build();
    let fields = boxed(&[token.upcast_ref(), names[0].upcast_ref()]);
    let connect_token = button("Connect with Token", &["pill"]);
    let connect_error = label("", &["error"]);
    let connect_page = page(&column(
        14,
        &[
            connect_title.upcast_ref(),
            connect_text.upcast_ref(),
            connect_spinner.upcast_ref(),
            connect.upcast_ref(),
            hint.upcast_ref(),
            fields.upcast_ref(),
            connect_token.upcast_ref(),
            connect_error.upcast_ref(),
        ],
    ));

    // Home
    let home_player = Player::new();
    let create = button("Create Room", &["suggested-action", "pill"]);
    let join = button("Join Room", &["pill"]);
    let name = boxed(&[names[1].upcast_ref()]);
    let home_page = page(&column(
        14,
        &[
            home_player.root.upcast_ref(),
            create.upcast_ref(),
            join.upcast_ref(),
            name.upcast_ref(),
        ],
    ));

    // Joining
    let join_spinner = gtk::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk::Align::Center)
        .build();
    let join_title = label("", &["title-2"]);
    let join_text = label("", &["dim-label"]);
    let retry = button("Try Again", &["suggested-action", "pill"]);
    let cancel = button("Cancel", &["pill"]);
    let joining_page = page(&column(
        14,
        &[
            join_spinner.upcast_ref(),
            join_title.upcast_ref(),
            join_text.upcast_ref(),
            retry.upcast_ref(),
            cancel.upcast_ref(),
        ],
    ));

    // Room
    let code = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("edit-copy-symbolic")
                .build(),
        )
        .css_classes(["pill", "room-code", "monospace"])
        .halign(gtk::Align::Center)
        .tooltip_text("Copy the room code")
        .build();
    let room_player = Player::new();
    let previous = icon_button("media-skip-backward-symbolic", "Previous", &["circular"]);
    let play = icon_button(
        "media-playback-start-symbolic",
        "Play",
        &["circular", "suggested-action"],
    );
    play.set_size_request(48, 48);
    let next = icon_button("media-skip-forward-symbolic", "Next", &["circular"]);
    let controls = gtk::Box::builder()
        .spacing(16)
        .halign(gtk::Align::Center)
        .build();
    for control in [&previous, &play, &next] {
        controls.append(control);
    }
    let people_title = label("", &["heading"]);
    people_title.set_halign(gtk::Align::Start);
    let people = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(6)
        .row_spacing(6)
        .max_children_per_line(3)
        .build();
    let queue_title = label("", &["heading"]);
    queue_title.set_halign(gtk::Align::Start);
    let queue = boxed(&[]);
    let room_page = page(&column(
        14,
        &[
            code.upcast_ref(),
            room_player.root.upcast_ref(),
            controls.upcast_ref(),
            people_title.upcast_ref(),
            people.upcast_ref(),
            queue_title.upcast_ref(),
            queue.upcast_ref(),
        ],
    ));

    let pages = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .vexpand(true)
        .build();
    pages.add_named(&connect_page, Some("connect"));
    pages.add_named(&home_page, Some("home"));
    pages.add_named(&joining_page, Some("joining"));
    pages.add_named(&room_page, Some("room"));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&pages));

    let menu = gio::Menu::new();
    menu.append(Some("Cider API Token…"), Some("app.token"));
    menu.append(Some("About Listen Together"), Some("app.about"));
    menu.append(Some("Quit"), Some("app.quit"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .tooltip_text("Main menu")
        .primary(true)
        .build();
    let status = label("", &["caption"]);
    let title = column(
        0,
        &[
            label("Listen Together", &["heading"]).upcast_ref(),
            status.upcast_ref(),
        ],
    );
    title.set_valign(gtk::Align::Center);
    let leave = gtk::Button::builder()
        .label("Leave")
        .css_classes(["destructive-action"])
        .build();
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    header.pack_start(&leave);
    header.pack_end(&menu_button);
    let banner = adw::Banner::builder()
        .title("Cider stopped responding, trying again")
        .button_label("Retry Now")
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.add_top_bar(&banner);
    view.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(application)
        .title("Listen Together")
        .icon_name(APP_ID)
        .default_width(400)
        .default_height(680)
        // Tiling window managers make it as small as they like
        .width_request(300)
        .height_request(200)
        .content(&view)
        .build();

    Widgets {
        window,
        toasts,
        pages,
        status,
        banner,
        leave,
        connect_title,
        connect_text,
        connect,
        connect_token,
        connect_error,
        connect_spinner,
        token,
        names,
        home_player,
        create,
        join,
        join_title,
        join_text,
        join_spinner,
        retry,
        cancel,
        code,
        room_player,
        controls,
        previous,
        play,
        next,
        people_title,
        people,
        queue_title,
        queue,
    }
}
