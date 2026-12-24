//! End-to-end tests: real sessions, real libp2p on loopback, simulated Cider

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cider_api::CiderClient;
use serde_json::{json, Value};
use tokio::runtime::Runtime;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::network::{NetworkConfig, NetworkEvent, NetworkHandle, NetworkManager};
use crate::sync::{PlaybackInfo, SyncMessage};

// ─── Simulated Cider ─────────────────────────────────────────────────────────

const DURATION: f64 = 300.0;

#[derive(Default)]
struct Sim {
    v2: bool,
    down: bool,
    song: Option<String>,
    /// Song that is still loading
    next: Option<(String, Instant)>,
    playing: bool,
    position: f64,
    since: Option<Instant>,
    queue: Vec<String>,
    /// Songs Apple does not have in this country
    blocked: Vec<String>,
    /// Songs with a different ID in this country
    renamed: HashMap<String, String>,
    loads: Vec<String>,
}

impl Sim {
    fn settle(&mut self) {
        if let Some((song, at)) = self.next.clone() {
            if Instant::now() >= at {
                self.next = None;
                self.start(&song);
                self.since = Some(at);
            }
        }
    }

    fn start(&mut self, song: &str) {
        self.song = Some(song.to_string());
        self.playing = true;
        self.position = 0.0;
        self.since = Some(Instant::now());
    }

    fn now(&self) -> f64 {
        match (self.playing, self.since) {
            (true, Some(at)) => self.position + at.elapsed().as_secs_f64(),
            _ => self.position,
        }
    }

    fn seek(&mut self, to: f64) {
        self.position = to;
        // Buffering
        self.since = Some(Instant::now() + Duration::from_millis(300));
    }

    fn set_playing(&mut self, playing: bool) {
        self.position = self.now();
        self.since = Some(Instant::now());
        self.playing = playing;
    }

    fn attributes(id: &str) -> Value {
        let name = format!(
            "Song {}",
            id.trim_start_matches("us").trim_start_matches("it")
        );
        json!({
            "name": name, "artistName": "Artist", "albumName": "Album",
            "artwork": { "width": 1, "height": 1, "url": "https://example.com/{w}x{h}.jpg" },
            "durationInMillis": (DURATION * 1000.0) as u64,
            "playParams": { "id": id, "kind": "song" }
        })
    }

    fn answer(&mut self, path: &str, body: &Value) -> ResponseTemplate {
        if path.starts_with("/socket.io") {
            return ResponseTemplate::new(404);
        }
        if self.down {
            return ResponseTemplate::new(500);
        }
        self.settle();
        let (version, action) = match path.strip_prefix("/api/v2") {
            Some(_) if !self.v2 => return ResponseTemplate::new(404).set_body_string("Not Found"),
            Some(rest) => (2, rest.trim_start_matches("/playback")),
            None => (1, path.trim_start_matches("/api/v1/playback")),
        };
        let data = match action {
            "/active" => json!({}),
            "" => json!({
                "state": if self.playing { "playing" } else { "paused" },
                "nowPlaying": self.song.as_deref().map(Self::attributes),
                "time": { "currentTime": self.now(), "duration": DURATION, "remaining": 0 },
                "repeatMode": "none"
            }),
            "/now-playing" => {
                let mut info = self.song.as_deref().map_or(json!({}), Self::attributes);
                info["currentPlaybackTime"] = json!(self.now());
                return ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "ok", "info": info }));
            }
            "/is-playing" => {
                return ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "ok", "is_playing": self.playing }))
            }
            "/play-item" => {
                let id = body["id"].as_str().unwrap().to_string();
                self.loads.push(id.clone());
                if !self.blocked.contains(&id) {
                    let id = self.renamed.get(&id).cloned().unwrap_or(id);
                    self.next = Some((id, Instant::now() + Duration::from_millis(400)));
                }
                json!({})
            }
            "/play" => {
                self.set_playing(true);
                json!({})
            }
            "/pause" => {
                self.set_playing(false);
                json!({})
            }
            "/seek" => {
                self.seek(body["position"].as_f64().unwrap());
                json!({})
            }
            "/queue/position" => json!({ "position": 0, "total": self.queue.len() + 1 }),
            "/queue/add-later" | "/play-later" => {
                self.queue.push(body["id"].as_str().unwrap().to_string());
                json!({})
            }
            "/queue" => {
                let tracks = self.queue.iter().map(
                    |id| json!({ "id": id, "type": "song", "attributes": Self::attributes(id) }),
                );
                if version == 1 {
                    let mut all = vec![json!({ "id": "x", "_state": { "current": 2 } })];
                    all.extend(tracks);
                    return ResponseTemplate::new(200).set_body_json(all);
                }
                json!({ "items": tracks.map(|t| json!({ "track": t })).collect::<Vec<_>>(), "position": 0 })
            }
            other => panic!("simulated Cider has no {other}"),
        };
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

struct Answer(Arc<Mutex<Sim>>);

impl Respond for Answer {
    fn respond(&self, r: &Request) -> ResponseTemplate {
        let body = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        self.0.lock().unwrap().answer(r.url.path(), &body)
    }
}

// ─── A user: session + Cider + UI ────────────────────────────────────────────

#[derive(Default)]
struct Ui {
    errors: Vec<String>,
    ended: Vec<String>,
}

struct UiCallback(Arc<Mutex<Ui>>);

impl SessionCallback for UiCallback {
    fn on_room_state_changed(&self, _: RoomState) {}
    fn on_track_changed(&self, _: Option<TrackInfo>) {}
    fn on_playback_changed(&self, _: PlaybackState) {}
    fn on_participant_joined(&self, _: Participant) {}
    fn on_participant_left(&self, _: String) {}
    fn on_room_ended(&self, reason: String) {
        self.0.lock().unwrap().ended.push(reason);
    }
    fn on_error(&self, message: String) {
        self.0.lock().unwrap().errors.push(message);
    }
    fn on_connected(&self) {}
    fn on_disconnected(&self) {}
    fn on_sync_status(&self, _: SyncStatus) {}
}

fn local_network() -> NetworkConfig {
    NetworkConfig {
        enable_mdns: false,
        enable_dht: false,
        loopback_only: true,
        ..Default::default()
    }
}

struct User {
    name: &'static str,
    session: Session,
    sim: Arc<Mutex<Sim>>,
    ui: Arc<Mutex<Ui>>,
    _server: MockServer,
    _runtime: Runtime,
}

impl User {
    fn new(name: &'static str, v2: bool) -> Self {
        // `RUST_LOG=cider_core=debug cargo test <name> -- --nocapture`
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        let runtime = Runtime::new().unwrap();
        let sim = Arc::new(Mutex::new(Sim {
            v2,
            ..Default::default()
        }));
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(Answer(Arc::clone(&sim)))
                .mount(&server)
                .await;
            server
        });
        let session = Session::with(CiderClient::with_base_url(server.uri()), local_network());
        session.set_signaling_url("http://127.0.0.1:9".into());
        let ui = Arc::new(Mutex::new(Ui::default()));
        session.set_callback(Box::new(UiCallback(Arc::clone(&ui))));
        Self {
            name,
            session,
            sim,
            ui,
            _server: server,
            _runtime: runtime,
        }
    }

    fn sim<R>(&self, f: impl FnOnce(&mut Sim) -> R) -> R {
        let mut sim = self.sim.lock().unwrap();
        sim.settle();
        f(&mut sim)
    }

    fn network(&self) -> NetworkHandle {
        self.session.ensure_network_running().unwrap()
    }

    fn id(&self) -> String {
        self.network().local_peer_id
    }

    fn host(&self) -> String {
        self.session.create_room(self.name.into()).unwrap()
    }

    /// Join a room, connecting only to `via`
    fn join(&self, code: &str, via: &User) {
        connect(&self.network(), &via.network());
        self.session
            .join_room(code.into(), self.name.into())
            .unwrap();
        wait(&format!("{} to join", self.name), 10, || {
            self.session.is_in_room()
        });
    }

    fn names(&self) -> Vec<String> {
        let state = self.session.get_room_state();
        let mut names: Vec<_> = state
            .iter()
            .flat_map(|s| &s.participants)
            .map(|p| p.display_name.clone())
            .collect();
        names.sort();
        names
    }

    fn is_playing(&self, song: &str) -> bool {
        self.sim(|s| s.playing && s.song.as_deref() == Some(song))
    }

    fn drift(&self, host: &User) -> f64 {
        (self.sim(|s| s.now()) - host.sim(|s| s.now())).abs()
    }

    fn follows(&self, host: &User) -> bool {
        let song = host.sim(|s| s.song.clone().unwrap());
        self.is_playing(&song) && self.drift(host) < 1.0
    }
}

fn connect(from: &NetworkHandle, to: &NetworkHandle) {
    wait("a listening address", 5, || {
        !to.listening_addresses().is_empty()
    });
    from.dial_peer(&to.listening_addresses()[0]).unwrap();
}

#[track_caller]
fn wait(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn sleep(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

// ─── Tests ───────────────────────────────────────────────────────────────────

fn listener_follows_the_host(host_v2: bool, listener_v2: bool) {
    let (a, b) = (User::new("Ada", host_v2), User::new("Bob", listener_v2));
    a.sim(|s| {
        s.start("1");
        s.seek(60.0);
        s.queue = vec!["7".into(), "8".into()];
    });
    b.sim(|s| s.start("99"));
    let code = a.host();
    b.join(&code, &a);
    wait("the first song", 10, || b.follows(&a));
    wait("names", 5, || {
        a.names() == ["Ada", "Bob"] && b.names() == a.names()
    });

    a.session.sync_pause().unwrap();
    wait("pause", 4, || b.sim(|s| !s.playing) && b.drift(&a) < 0.6);
    a.session.sync_play().unwrap();
    wait("resume", 5, || b.follows(&a));

    // The host does something in Cider itself
    a.sim(|s| s.seek(200.0));
    wait("seek", 6, || b.follows(&a));
    a.sim(|s| s.start("2"));
    wait("next song", 8, || b.is_playing("2") && b.follows(&a));
    let track = b.session.get_room_state().unwrap().current_track.unwrap();
    assert_eq!(
        (track.song_id.as_str(), track.name.as_str()),
        ("2", "Song 2")
    );

    // The listener wanders off
    b.sim(|s| s.start("99"));
    wait("return to the host's song", 8, || b.follows(&a));

    b.session.request_queue_add("9".into()).unwrap();
    wait("the queue", 5, || {
        let queue = b.session.get_room_state().unwrap().queue;
        queue.iter().map(|t| t.song_id.as_str()).eq(["7", "8", "9"])
    });
    assert!(b.ui.lock().unwrap().errors.is_empty());
}

#[test]
fn follow_v2_to_v1() {
    listener_follows_the_host(true, false);
}

#[test]
fn follow_v1_to_v2() {
    listener_follows_the_host(false, true);
}

#[test]
fn transfer_keeps_the_room_going() {
    let users = [
        User::new("Ada", true),
        User::new("Bob", true),
        User::new("Cleo", false),
    ];
    let [a, b, c] = &users;
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, a);
    c.join(&code, a);
    connect(&c.network(), &b.network());
    wait("everybody", 10, || {
        users.iter().all(|u| u.names() == ["Ada", "Bob", "Cleo"])
    });

    a.session.transfer_host(b.id()).unwrap();
    wait("the new host", 5, || {
        users
            .iter()
            .all(|u| u.session.get_room_state().unwrap().host_peer_id == b.id())
    });
    assert!(b.session.is_host() && !a.session.is_host());
    assert!(a.session.sync_pause().is_err());
    b.sim(|s| s.start("2"));
    wait("the new host's song", 8, || a.follows(b) && c.follows(b));

    // Longer than the timeout after which 1.2.0 fell apart
    sleep(17);
    assert!(users.iter().all(|u| u.session.is_in_room()));
    b.sim(|s| s.start("3"));
    wait("another song", 8, || a.follows(b) && c.follows(b));

    // And back
    b.session.transfer_host(a.id()).unwrap();
    wait("the old host", 5, || {
        a.session.is_host() && !b.session.is_host()
    });
    a.sim(|s| s.start("4"));
    wait("the old host's song", 8, || b.follows(a) && c.follows(a));
}

#[test]
fn a_host_can_hand_over_and_leave_at_once() {
    let users = [
        User::new("Ada", true),
        User::new("Bob", true),
        User::new("?", true),
    ];
    let [a, b, c] = &users;
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, a);
    c.join(&code, a);
    connect(&c.network(), &b.network());
    wait("everybody", 10, || {
        users
            .iter()
            .all(|u| u.names() == ["Ada", "Bob", "Listener"])
    });
    a.session.transfer_host(b.id()).unwrap();
    a.session.leave_room().unwrap();
    wait("the new host", 5, || {
        b.session.is_host()
            && c.session
                .get_room_state()
                .is_some_and(|s| s.host_peer_id == b.id())
    });
    b.sim(|s| s.start("2"));
    wait("the new host's song", 8, || c.follows(b));
    sleep(3);
    assert!(b.session.is_in_room() && c.session.is_in_room());
    assert!(b.ui.lock().unwrap().ended.is_empty());

    // Many requests at once keep their order, and a flood has a limit
    for n in 100..200 {
        c.session.request_queue_add(n.to_string()).unwrap();
    }
    wait("some songs", 10, || b.sim(|s| s.queue.len() >= 5));
    b.sim(|s| assert_eq!(s.queue[..5], ["100", "101", "102", "103", "104"]));
    sleep(18);
    b.sim(|s| assert!(s.queue.len() < 40, "{} songs", s.queue.len()));
}

#[test]
fn a_room_that_ended_can_be_followed_by_another() {
    let (a, b) = (User::new("Ada", true), User::new("Bob", true));
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, &a);
    wait("the first song", 10, || b.follows(&a));

    a.session.leave_room().unwrap();
    wait("the end", 5, || !b.session.is_in_room());
    assert_eq!(b.ui.lock().unwrap().ended.len(), 1);
    wait("silence", 3, || b.sim(|s| !s.playing));
    assert!(a.sim(|s| s.playing), "the host keeps listening");

    // Roles reversed, on the same connection
    b.sim(|s| s.start("5"));
    let code = b.host();
    a.join(&code, &b);
    wait("the second room", 10, || a.follows(&b));
}

#[test]
fn joining_times_out_and_leaves_no_trace() {
    let b = User::new("Bob", true);
    b.session
        .join_room("ABCDEFGH".into(), "Bob".into())
        .unwrap();
    assert!(b.session.create_room("Bob".into()).is_err());
    // Cancel and try again: the first attempt must not end the second early
    sleep(5);
    b.session.leave_room().unwrap();
    b.session
        .join_room("ABCDEFGH".into(), "Bob".into())
        .unwrap();
    sleep(27);
    assert!(b.ui.lock().unwrap().errors.is_empty());
    wait("the timeout", 6, || !b.ui.lock().unwrap().errors.is_empty());
    assert!(b.ui.lock().unwrap().errors[0].contains("not found"));

    let a = User::new("Ada", true);
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, &a);
    assert_eq!(b.ui.lock().unwrap().errors.len(), 1);
}

/// `c` reaches the host only through `b`, and `m` is up to no good.
#[test]
fn authority_is_about_the_author_not_the_messenger() {
    let (a, b, c) = (
        User::new("Ada", true),
        User::new("Bob", true),
        User::new("Cleo", true),
    );
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, &a);
    c.join(&code, &b);
    wait("the song over two hops", 10, || c.follows(&a));
    wait("the full list", 10, || {
        [&a, &b, &c]
            .iter()
            .all(|u| u.names() == ["Ada", "Bob", "Cleo"])
    });

    // Connected to the host, which forwards everything it says
    let runtime = Runtime::new().unwrap();
    let raw_code = code.replace('-', "");
    let (m, mut events) = runtime.block_on(async {
        NetworkManager::with_config(local_network())
            .unwrap()
            .start()
            .unwrap()
    });
    connect(&m, &a.network());
    m.join_room(&raw_code).unwrap();
    runtime.block_on(async {
        while !matches!(events.recv().await, Some(NetworkEvent::Message { .. })) {}
    });
    let stamp = current_time_ms();
    let playback = PlaybackInfo {
        is_playing: false,
        position_ms: 1,
        timestamp_ms: stamp,
    };
    for forged in [
        SyncMessage::RoomState {
            room_code: raw_code.clone(),
            host_peer_id: m.local_peer_id.clone(),
            participants: vec![],
            current_track: None,
            playback: playback.clone(),
            term: 5,
        },
        SyncMessage::RoomState {
            room_code: raw_code.clone(),
            host_peer_id: a.id(),
            participants: vec![],
            current_track: None,
            playback: playback.clone(),
            term: 0,
        },
        SyncMessage::TransferHost {
            new_host_peer_id: m.local_peer_id.clone(),
            term: 1,
        },
        SyncMessage::TransferHost {
            new_host_peer_id: m.local_peer_id.clone(),
            term: 0,
        },
        SyncMessage::Pause {
            position_ms: 1,
            timestamp_ms: stamp,
        },
        SyncMessage::Heartbeat {
            track_id: Some("666".into()),
            playback,
        },
        SyncMessage::QueueUpdate { queue: vec![] },
    ] {
        m.broadcast(&raw_code, forged).unwrap();
    }
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        for u in [&a, &b, &c] {
            assert!(u.is_playing("1"), "{} was disturbed", u.name);
            assert_eq!(u.session.get_room_state().unwrap().host_peer_id, a.id());
        }
    }
}

#[test]
fn the_room_survives_a_restart_of_the_hosts_cider() {
    let (a, b) = (User::new("Ada", true), User::new("Bob", true));
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, &a);
    wait("the first song", 10, || b.follows(&a));

    a.sim(|s| s.down = true);
    wait("silence", 10, || b.sim(|s| !s.playing));
    sleep(16);
    assert!(b.session.is_in_room());
    a.sim(|s| {
        s.down = false;
        s.start("2");
    });
    wait("music again", 10, || b.follows(&a));
}

#[test]
fn songs_that_are_missing_or_renamed_in_the_listeners_country() {
    let (a, b) = (User::new("Ada", true), User::new("Bob", true));
    a.sim(|s| s.start("us1"));
    b.sim(|s| {
        s.blocked.push("us2".into());
        s.renamed.insert("us1".into(), "it1".into());
    });
    let code = a.host();
    b.join(&code, &a);
    wait("the renamed song", 10, || {
        b.is_playing("it1") && b.drift(&a) < 1.0
    });
    sleep(4);
    assert_eq!(b.sim(|s| s.loads.clone()), ["us1"], "loaded once");

    a.sim(|s| s.start("us2"));
    wait("the error", 15, || !b.ui.lock().unwrap().errors.is_empty());
    wait("silence", 3, || b.sim(|s| !s.playing));
    sleep(4);
    assert_eq!(b.ui.lock().unwrap().errors.len(), 1, "reported once");
    assert_eq!(b.sim(|s| s.loads.len()), 2, "not hammered");

    a.sim(|s| s.start("3"));
    wait("the next song", 8, || b.follows(&a));
}

#[test]
fn a_listener_that_vanishes_is_removed() {
    let (a, b) = (User::new("Ada", true), User::new("Bob", true));
    a.sim(|s| s.start("1"));
    let code = a.host();
    b.join(&code, &a);
    wait("both", 5, || a.names() == ["Ada", "Bob"]);
    b.network().shutdown(); // no goodbye
    wait("the ghost to go", 32, || a.names() == ["Ada"]);
}

// ─── With a real Cider ───────────────────────────────────────────────────────

/// Mutes Cider, and stops it and restores the volume at the end
struct Quiet {
    client: CiderClient,
    runtime: Runtime,
    volume: f32,
}

impl Quiet {
    fn new(client: CiderClient) -> Self {
        let runtime = Runtime::new().unwrap();
        let volume = runtime.block_on(async {
            let volume = client.v2().audio().volume().await.unwrap();
            client.v2().audio().set_volume(0.0).await.unwrap();
            volume
        });
        Self {
            client,
            runtime,
            volume,
        }
    }

    fn status(&self) -> crate::player::Status {
        let player = crate::player::Player::new(self.client.clone());
        self.runtime.block_on(player.status()).unwrap_or_default()
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        self.runtime.block_on(async {
            let v2 = self.client.v2();
            // A song that is still loading starts after a stop, so let it settle
            let _ = v2.playback().pause().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = v2.playback().stop().await;
            let _ = v2.queue().clear().await;
            let _ = v2.audio().set_volume(self.volume).await;
        });
    }
}

/// Needs a running, signed-in Cider 4 that is not in use:
/// `CIDER_TEST_TOKEN=… cargo test -p cider-core live -- --ignored --nocapture`
#[test]
#[ignore = "controls a real Cider"]
fn live_cider_as_listener_and_as_host() {
    let token = std::env::var("CIDER_TEST_TOKEN").expect("CIDER_TEST_TOKEN");
    let client = CiderClient::new().with_token(token);
    let quiet = Quiet::new(client.clone());
    let songs: Vec<String> = quiet.runtime.block_on(async {
        let options = cider_api::v2::SearchOptions {
            types: vec!["songs".into()],
            limit: Some(3),
            ..Default::default()
        };
        let found = client.v2().catalog().search("daft punk", &options).await;
        let found = found.unwrap()["results"]["songs"]["data"].clone();
        let ids = found.as_array().unwrap().iter();
        ids.map(|s| s["id"].as_str().unwrap().to_string()).collect()
    });

    let real = || {
        let mut user = User::new("Real", true);
        user.session = Session::with(client.clone(), local_network());
        user.session.set_signaling_url("http://127.0.0.1:9".into());
        user.session
            .set_callback(Box::new(UiCallback(Arc::clone(&user.ui))));
        user
    };
    let since = |t: Instant| format!("{:.2}s", t.elapsed().as_secs_f64());

    // As a listener
    {
        let (a, r) = (User::new("Ada", true), real());
        let drift = || quiet.status().position_ms as i64 - (a.sim(|s| s.now()) * 1000.0) as i64;
        let on = |song: &str| {
            let s = quiet.status();
            s.is_playing && s.song_id() == Some(song)
        };
        a.sim(|s| {
            s.start(&songs[0]);
            s.seek(40.0);
        });
        let code = a.host();
        let t = Instant::now();
        r.join(&code, &a);
        wait("the first song", 20, || {
            on(&songs[0]) && drift().abs() < 1500
        });
        eprintln!("listener: joined and in sync after {}", since(t));
        for _ in 0..6 {
            sleep(2);
            eprintln!("listener: drift {:+} ms", drift());
        }
        assert!(drift().abs() < 1500);

        let t = Instant::now();
        a.session.sync_pause().unwrap();
        wait("pause", 5, || !quiet.status().is_playing);
        eprintln!("listener: paused after {}", since(t));
        a.session.sync_play().unwrap();
        wait("resume", 5, || quiet.status().is_playing);

        a.sim(|s| s.seek(100.0));
        wait("seek", 8, || drift().abs() < 1500);
        let t = Instant::now();
        a.sim(|s| s.start(&songs[1]));
        wait("next song", 15, || on(&songs[1]) && drift().abs() < 1500);
        eprintln!("listener: next song after {}", since(t));
        for _ in 0..4 {
            sleep(2);
            eprintln!("listener: drift {:+} ms", drift());
        }
        assert!(drift().abs() < 1000);
        assert!(r.ui.lock().unwrap().errors.is_empty());
        a.session.leave_room().unwrap();
        wait("silence", 6, || !quiet.status().is_playing);
    }

    // As the host
    let (r, b) = (real(), User::new("Bob", true));
    let play = |song: &str| {
        let v2 = client.v2();
        let play = async { v2.playback().play_item("songs", song).await };
        quiet.runtime.block_on(play).unwrap();
    };
    play(&songs[2]);
    let code = r.host();
    b.join(&code, &r);
    wait("the real song", 15, || b.is_playing(&songs[2]));
    let drift = || (b.sim(|s| s.now()) * 1000.0) as i64 - quiet.status().position_ms as i64;
    for _ in 0..4 {
        sleep(2);
        eprintln!("host: listener drift {:+} ms", drift());
    }
    assert!(drift().abs() < 1000);

    // Things done in Cider itself, seen through its events
    let t = Instant::now();
    quiet
        .runtime
        .block_on(client.v2().playback().pause())
        .unwrap();
    wait("pause", 5, || b.sim(|s| !s.playing));
    eprintln!("host: pause arrived after {}", since(t));
    quiet
        .runtime
        .block_on(client.v2().playback().play())
        .unwrap();
    wait("resume", 5, || b.sim(|s| s.playing));
    quiet
        .runtime
        .block_on(client.v2().playback().seek(90.0))
        .unwrap();
    wait("seek", 6, || b.sim(|s| s.now() > 85.0));
    let t = Instant::now();
    play(&songs[0]);
    wait("next song", 15, || b.is_playing(&songs[0]));
    eprintln!("host: next song after {}", since(t));

    b.session.request_queue_add(songs[1].clone()).unwrap();
    wait("the queue", 8, || {
        let queue = b.session.get_room_state().unwrap().queue;
        queue.iter().any(|t| t.song_id == songs[1])
    });
}
