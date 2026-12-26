//! What the app knows, and how events change it. No GTK in here.

use std::time::{Duration, Instant};

use cider_core::ffi::{
    CoreError, CurrentPlayback, PlaybackState, RoomState, SessionCallback, SyncStatus, TrackInfo,
};

#[derive(Debug)]
pub enum Event {
    // From the core
    RoomState(RoomState),
    Track(Option<TrackInfo>),
    Playback(PlaybackState),
    RoomEnded(String),
    Error(String),
    Connected,
    Sync(SyncStatus),
    // Answers to what we asked for
    Checked {
        result: Result<(), CoreError>,
        show_error: bool,
    },
    Token(Result<String, CoreError>),
    Polled(Result<CurrentPlayback, CoreError>),
    Created(Result<String, CoreError>),
    JoinFailed {
        attempt: u64,
        error: CoreError,
    },
    TransferFailed(CoreError),
}

/// Hands the core's callbacks, which come from its own threads, to the app
pub struct Callback(pub async_channel::Sender<Event>);

impl Callback {
    fn send(&self, event: Event) {
        // Fails only while the app is closing
        let _ = self.0.send_blocking(event);
    }
}

impl SessionCallback for Callback {
    fn on_room_state_changed(&self, state: RoomState) {
        self.send(Event::RoomState(state));
    }
    fn on_track_changed(&self, track: Option<TrackInfo>) {
        self.send(Event::Track(track));
    }
    fn on_playback_changed(&self, playback: PlaybackState) {
        self.send(Event::Playback(playback));
    }
    // The room state follows
    fn on_participant_joined(&self, _: cider_core::ffi::Participant) {}
    fn on_participant_left(&self, _: String) {}
    fn on_room_ended(&self, reason: String) {
        self.send(Event::RoomEnded(reason));
    }
    fn on_error(&self, message: String) {
        self.send(Event::Error(message));
    }
    fn on_connected(&self) {
        self.send(Event::Connected);
    }
    // Answers our own leaving, when the state is reset already
    fn on_disconnected(&self) {}
    fn on_sync_status(&self, status: SyncStatus) {
        self.send(Event::Sync(status));
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum View {
    Home,
    Creating,
    Searching,
    Connecting,
    JoinTimeout,
    Room,
}

impl View {
    fn is_joining(self) -> bool {
        matches!(self, View::Searching | View::Connecting | View::JoinTimeout)
    }
}

/// Moves on by itself between two updates
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    position_ms: u64,
    playing: bool,
    since: Instant,
}

impl Progress {
    fn set(&mut self, position_ms: u64, playing: bool) {
        if (self.position_ms, self.playing) != (position_ms, playing) {
            *self = Self {
                position_ms,
                playing,
                since: Instant::now(),
            };
        }
    }

    pub fn position(&self, duration_ms: u64) -> u64 {
        let moved = match self.playing {
            true => self.since.elapsed().as_millis() as u64,
            false => 0,
        };
        (self.position_ms + moved).min(duration_ms)
    }
}

pub struct Model {
    pub view: View,
    pub connected: bool,
    pub checking: bool,
    pub requesting_access: bool,
    /// Cider stopped answering while we were connected
    pub lost: bool,
    pub connection_error: Option<String>,
    pub room: Option<RoomState>,
    pub now_playing: Option<TrackInfo>,
    pub playing: bool,
    pub sync: Option<SyncStatus>,
    pub progress: Progress,
    pub joining_code: Option<String>,
    attempt: u64,
    failures: u32,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            view: View::Home,
            connected: false,
            checking: false,
            requesting_access: false,
            lost: false,
            connection_error: None,
            room: None,
            now_playing: None,
            playing: false,
            sync: None,
            progress: Progress {
                position_ms: 0,
                playing: false,
                since: Instant::now(),
            },
            joining_code: None,
            attempt: 0,
            failures: 0,
        }
    }
}

fn connection_message(error: &CoreError) -> String {
    match error {
        CoreError::CiderNotReachable => "Cider is not running or not reachable".into(),
        CoreError::CiderApiError(message) => message.clone(),
        error => error.to_string(),
    }
}

impl Model {
    pub fn in_room(&self) -> bool {
        self.view == View::Room
    }

    pub fn is_host(&self) -> bool {
        self.room
            .as_ref()
            .is_some_and(|r| r.local_peer_id == r.host_peer_id)
    }

    fn follows_host(&self) -> bool {
        self.in_room() && !self.is_host()
    }

    /// Whether to keep asking Cider what it plays
    pub fn polls(&self) -> bool {
        self.connected || self.in_room()
    }

    pub fn poll_delay(&self) -> Duration {
        match self.failures {
            0 => Duration::from_millis(1500),
            _ => Duration::from_secs(3),
        }
    }

    /// The host's track for a listener, otherwise our own
    pub fn track(&self) -> Option<&TrackInfo> {
        if self.follows_host() {
            self.room.as_ref()?.current_track.as_ref()
        } else {
            self.now_playing.as_ref()
        }
    }

    pub fn creating(&mut self) {
        self.view = View::Creating;
        self.room = None;
    }

    /// Returns the number of this attempt
    pub fn joining(&mut self, code: String) -> u64 {
        self.view = View::Searching;
        self.joining_code = Some(code);
        self.room = None;
        self.attempt += 1;
        self.attempt
    }

    /// Left, ended or cancelled
    pub fn reset_room(&mut self) {
        self.view = View::Home;
        self.room = None;
        self.sync = None;
        self.joining_code = None;
        self.attempt += 1;
        self.update_progress();
    }

    fn update_progress(&mut self) {
        let (position, playing) = match (self.follows_host(), &self.room, &self.now_playing) {
            (true, Some(room), _) => (room.playback.position_ms, room.playback.is_playing),
            (_, _, Some(track)) => (track.position_ms, self.playing),
            _ => (0, false),
        };
        self.progress.set(position, playing);
    }

    /// Returns a message to show the user, if there is one
    pub fn apply(&mut self, event: Event) -> Option<String> {
        let mut message = None;
        match event {
            Event::RoomState(state) => {
                // May have been sent just before we left or cancelled
                let expected = match self.view {
                    View::Home => false,
                    view if view.is_joining() => {
                        self.joining_code.as_ref() == Some(&state.room_code)
                    }
                    _ => true,
                };
                if expected {
                    self.room = Some(state);
                    if self.view == View::Searching {
                        self.view = View::Connecting;
                    }
                }
            }
            Event::Track(track) => {
                if let Some(room) = &mut self.room {
                    room.current_track = track;
                }
            }
            Event::Playback(playback) => {
                if let Some(room) = &mut self.room {
                    room.playback = playback;
                }
            }
            Event::RoomEnded(reason) => {
                // Otherwise we left first
                if self.room.is_some() {
                    self.reset_room();
                    message = Some(reason);
                }
            }
            Event::Error(text) => {
                if text.starts_with("Room ") && text.ends_with(" not found") {
                    // Unless it is about a join that was cancelled
                    let ours = self.joining_code.as_ref().is_some_and(|c| text.contains(c));
                    if self.view.is_joining() && ours {
                        self.view = View::JoinTimeout;
                    }
                } else {
                    message = Some(text);
                }
            }
            Event::Connected => {
                // The room state comes first
                if self.view.is_joining() && self.room.is_some() {
                    self.view = View::Room;
                    self.joining_code = None;
                }
            }
            Event::Sync(status) => {
                if self.in_room() {
                    self.sync = Some(status);
                }
            }
            Event::Checked { result, show_error } => {
                self.checking = false;
                match result {
                    Ok(()) => self.cider_answered(),
                    Err(error) => {
                        self.connected = false;
                        if show_error {
                            self.connection_error = Some(connection_message(&error));
                        }
                    }
                }
            }
            Event::Token(result) => {
                self.requesting_access = false;
                if let Err(error) = result {
                    self.connection_error = Some(connection_message(&error));
                }
            }
            Event::Polled(Ok(playback)) => {
                self.cider_answered();
                self.now_playing = playback.track;
                self.playing = playback.is_playing;
            }
            Event::Polled(Err(_)) => {
                self.failures += 1;
                self.lost |= self.failures >= 3;
                if self.failures >= 5 {
                    self.now_playing = None;
                    self.playing = false;
                }
            }
            Event::Created(Ok(_)) => {
                if self.view == View::Creating {
                    self.view = View::Room;
                }
            }
            Event::Created(Err(error)) => {
                self.reset_room();
                message = Some(format!("Failed to create room: {error}"));
            }
            Event::JoinFailed { attempt, error } => {
                if attempt == self.attempt {
                    self.reset_room();
                    message = Some(format!("Failed to join room: {error}"));
                }
            }
            Event::TransferFailed(error) => {
                message = Some(format!("Failed to transfer host: {error}"));
            }
        }
        self.update_progress();
        message
    }

    fn cider_answered(&mut self) {
        self.connected = true;
        self.connection_error = None;
        self.lost = false;
        self.failures = 0;
    }
}

/// Letters and numbers only, eight at most
pub fn clean_code(input: &str) -> String {
    input
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<String>()
        .to_ascii_uppercase()
}

pub fn format_code(code: &str) -> String {
    match code.len() {
        5.. if code.is_ascii() => format!("{}-{}", &code[..4], &code[4..]),
        _ => code.into(),
    }
}

pub fn format_time(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(code: &str, host: &str) -> RoomState {
        RoomState {
            room_code: code.into(),
            local_peer_id: "me".into(),
            host_peer_id: host.into(),
            participants: vec![],
            current_track: None,
            playback: PlaybackState {
                is_playing: false,
                position_ms: 1000,
                timestamp_ms: 0,
            },
            queue: vec![],
        }
    }

    #[test]
    fn joins_when_state_and_connection_arrive() {
        let mut m = Model::default();
        m.joining("ABCD2345".into());
        m.apply(Event::Connected);
        assert_eq!(m.view, View::Searching);
        m.apply(Event::RoomState(room("OTHER234", "host")));
        assert!(m.room.is_none());
        m.apply(Event::RoomState(room("ABCD2345", "host")));
        assert_eq!(m.view, View::Connecting);
        m.apply(Event::Connected);
        assert!(m.in_room() && !m.is_host());
        assert_eq!(m.progress.position(5000), 1000);
    }

    #[test]
    fn late_events_do_not_bring_a_left_room_back() {
        let mut m = Model::default();
        let attempt = m.joining("ABCD2345".into());
        m.reset_room();
        assert!(m
            .apply(Event::RoomState(room("ABCD2345", "host")))
            .is_none());
        assert!(m
            .apply(Event::Error("Room ABCD2345 not found".into()))
            .is_none());
        assert!(m.apply(Event::RoomEnded("Host left".into())).is_none());
        let late = Event::JoinFailed {
            attempt,
            error: CoreError::JoinTimeout,
        };
        assert!(m.apply(late).is_none());
        assert_eq!(m.view, View::Home);
    }

    #[test]
    fn timeout_only_counts_for_the_current_code() {
        let mut m = Model::default();
        m.joining("ABCD2345".into());
        m.apply(Event::Error("Room XXXX2345 not found".into()));
        assert_eq!(m.view, View::Searching);
        m.apply(Event::Error("Room ABCD2345 not found".into()));
        assert_eq!(m.view, View::JoinTimeout);
    }

    #[test]
    fn room_end_is_shown_and_resets() {
        let mut m = Model::default();
        m.creating();
        m.apply(Event::RoomState(room("ABCD2345", "me")));
        m.apply(Event::Created(Ok("ABCD2345".into())));
        assert!(m.in_room() && m.is_host());
        let shown = m.apply(Event::RoomEnded("Host left".into()));
        assert_eq!(shown.as_deref(), Some("Host left"));
        assert_eq!(m.view, View::Home);
    }

    #[test]
    fn cider_is_lost_after_three_failures_and_comes_back() {
        let mut m = Model::default();
        for _ in 0..2 {
            m.apply(Event::Polled(Err(CoreError::CiderNotReachable)));
        }
        assert!(!m.lost);
        m.apply(Event::Polled(Err(CoreError::CiderNotReachable)));
        assert!(m.lost);
        m.apply(Event::Polled(Ok(CurrentPlayback {
            track: None,
            is_playing: false,
        })));
        assert!(!m.lost && m.connected);
    }

    #[test]
    fn codes_and_times() {
        assert_eq!(clean_code("abcd-2345-zz"), "ABCD2345");
        assert_eq!(clean_code("é a"), "A");
        assert_eq!(format_code("ABCD2345"), "ABCD-2345");
        assert_eq!(format_code("ABCD"), "ABCD");
        assert_eq!(format_time(61_999), "1:01");
    }
}
