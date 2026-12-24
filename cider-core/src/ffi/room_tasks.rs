//! State shared by everything in a session, and the background tasks of a room
//!
//! Every room we enter and every change of role gets a new epoch. Tasks belong
//! to one epoch: they are aborted when it ends, and whatever they still do in
//! that moment is ignored, because it is checked against the current epoch.

use std::future::Future;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch, Notify};
use tokio::task::AbortHandle;
use tracing::{debug, info, warn};

use super::types::{current_time_ms, CalibrationSample, SessionCallback, SyncStatus, TrackInfo};
use crate::clock::HostClock;
use crate::follower::{Follower, Measurement, Target};
use crate::network::{NetworkHandle, SignalingClient};
use crate::player::{is_shareable, Player, Status};
use crate::seek_calibrator::SharedSeekCalibrator;
use crate::sync::{PlaybackInfo, Room, RoomState, SyncMessage};

/// How often the host looks at its Cider when no event arrives
const POLL_INTERVAL: Duration = Duration::from_millis(1500);
/// Lets the events that belong to one action arrive together
const EVENT_DEBOUNCE: Duration = Duration::from_millis(80);
const EVENT_RECONNECT: Duration = Duration::from_secs(15);
/// Position change that cannot be explained by playing on
const JUMP_MS: u64 = 750;
/// Polls that may fail before the host reports that nothing is playing
const MAX_FAILED_POLLS: u32 = 3;

const PING_INTERVAL: Duration = Duration::from_secs(5);
/// The first pings come faster, to know the host's clock early
const FIRST_PINGS: u32 = 4;
const FIRST_PING_INTERVAL: Duration = Duration::from_millis(400);

const HOST_LEFT_GRACE: Duration = Duration::from_millis(1500);
const HOST_TIMEOUT: Duration = Duration::from_secs(15);
/// Listeners ping every 5 seconds
const LISTENER_TIMEOUT: Duration = Duration::from_secs(25);

const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_QUEUE_REQUESTS: usize = 32;
const QUEUE_REQUEST_GAP: Duration = Duration::from_millis(500);

/// Gossipsub refuses messages above 64 KiB
const MAX_QUEUE_BYTES: usize = 48 * 1024;

pub(super) struct RoomCell {
    pub epoch: u64,
    pub room: Room,
}

#[derive(Default)]
struct Tasks {
    epoch: u64,
    handles: Vec<AbortHandle>,
}

pub(super) struct Shared {
    pub room: RwLock<RoomCell>,
    pub player: Arc<RwLock<Player>>,
    pub callback: RwLock<Option<Arc<dyn SessionCallback>>>,
    pub network: RwLock<Option<NetworkHandle>>,
    pub signaling: RwLock<SignalingClient>,
    pub clock: Arc<Mutex<HostClock>>,
    pub calibrator: SharedSeekCalibrator,
    pub target: watch::Sender<Target>,
    /// Songs that listeners asked for (host)
    queue_requests: Mutex<Option<mpsc::Sender<String>>>,
    /// Makes the host loop look at Cider right away
    pub poke: Notify,
    tasks: Mutex<Tasks>,
    runtime: tokio::runtime::Handle,
}

impl Shared {
    pub fn new(player: Player, runtime: tokio::runtime::Handle) -> Self {
        Self {
            room: RwLock::new(RoomCell {
                epoch: 0,
                room: Room::None,
            }),
            player: Arc::new(RwLock::new(player)),
            callback: RwLock::new(None),
            network: RwLock::new(None),
            signaling: RwLock::new(SignalingClient::new()),
            clock: Arc::default(),
            calibrator: crate::seek_calibrator::new_shared_calibrator(),
            target: watch::Sender::new(Target::default()),
            queue_requests: Mutex::default(),
            poke: Notify::new(),
            tasks: Mutex::default(),
            runtime,
        }
    }

    // === Access ===

    pub fn player(&self) -> Player {
        self.player.read().unwrap().clone()
    }

    pub fn local_peer_id(&self) -> String {
        let network = self.network.read().unwrap();
        network
            .as_ref()
            .map(|n| n.local_peer_id.clone())
            .unwrap_or_default()
    }

    /// Call the UI. Never call this with the room locked.
    pub fn notify(&self, f: impl FnOnce(&dyn SessionCallback)) {
        let callback = self.callback.read().unwrap().clone();
        if let Some(cb) = callback {
            f(cb.as_ref());
        }
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&mut RoomState) -> R) -> Option<R> {
        self.room.write().unwrap().room.state_mut().map(f)
    }

    /// Like `with_state`, but only if the room and our role are still the same
    fn in_epoch<R>(&self, epoch: u64, f: impl FnOnce(&mut RoomState) -> R) -> Option<R> {
        let mut cell = self.room.write().unwrap();
        if cell.epoch != epoch {
            return None;
        }
        cell.room.state_mut().map(f)
    }

    // === Sending ===

    /// Send to the room we are in (or joining)
    pub fn broadcast(&self, message: SyncMessage) {
        let cell = self.room.read().unwrap();
        if let Some(code) = cell.room.code() {
            self.broadcast_to(code, message);
        }
    }

    /// Whoever sends room state holds the room lock until it is sent. Messages
    /// get their sequence number in sending order, so an old state sent after
    /// a newer one would win.
    fn broadcast_to(&self, code: &str, message: SyncMessage) {
        if let Some(network) = self.network.read().unwrap().as_ref() {
            let _ = network.broadcast(code, message);
        }
    }

    /// Host: send the participants, the track and optionally the queue
    pub fn broadcast_room_state(&self, with_queue: bool) {
        let cell = self.room.read().unwrap();
        let Some(s) = cell.room.state().filter(|s| s.is_host()) else {
            return;
        };
        self.broadcast_to(
            &s.room_code,
            SyncMessage::RoomState {
                room_code: s.room_code.clone(),
                host_peer_id: s.host_peer_id.clone(),
                participants: s.participant_list().into_iter().cloned().collect(),
                current_track: s.current_track.clone(),
                playback: s.playback.clone(),
                term: s.term,
            },
        );
        if with_queue {
            let queue = s.queue.clone();
            self.broadcast_to(&s.room_code, SyncMessage::QueueUpdate { queue });
        }
    }

    /// Announce how to reach us, for people joining over the internet
    pub fn publish_addresses(&self, addresses: Vec<String>) {
        let code = {
            let cell = self.room.read().unwrap();
            match cell.room.code() {
                Some(code) => code.to_string(),
                None => return,
            }
        };
        let signaling = self.signaling.read().unwrap().clone();
        let peer_id = self.local_peer_id();
        info!("Publishing {} addresses to signaling", addresses.len());
        self.runtime.spawn(async move {
            if let Err(e) = signaling.publish_room(&code, &peer_id, addresses).await {
                warn!("Failed to publish to signaling: {}", e);
            }
        });
    }

    // === Lifecycle ===

    /// Move to a new room (or `Room::None`), stopping everything that belongs
    /// to the old one. Returns the new epoch.
    pub fn replace_room(&self, room: Room) -> u64 {
        let epoch = {
            let mut cell = self.room.write().unwrap();
            cell.epoch += 1;
            cell.room = room;
            cell.epoch
        };
        self.stop_tasks(epoch);
        epoch
    }

    /// Leave the room of `epoch`, on the network too. Does nothing if we have
    /// moved on since. Returns whether we were a listener in it, or `None`.
    fn close(&self, epoch: u64) -> Option<bool> {
        let (was_listener, new_epoch) = {
            let mut cell = self.room.write().unwrap();
            if cell.epoch != epoch || !cell.room.is_busy() {
                return None;
            }
            let was_listener = cell.room.state().is_some_and(|s| !s.is_host());
            cell.room = Room::None;
            cell.epoch += 1;
            // While the room is locked, so that a room entered right after
            // this cannot be the one that gets left
            if let Some(network) = self.network.read().unwrap().as_ref() {
                let _ = network.leave_room();
            }
            (was_listener, cell.epoch)
        };
        self.stop_tasks(new_epoch);
        Some(was_listener)
    }

    /// The user leaves
    pub fn leave(&self) -> bool {
        let epoch = self.room.read().unwrap().epoch;
        self.close(epoch).is_some()
    }

    /// The room is gone: stop the music and tell the user
    pub fn end_room(self: &Arc<Self>, epoch: u64, reason: &str) {
        if let Some(was_listener) = self.close(epoch) {
            info!("Room ended: {}", reason);
            if was_listener {
                let me = Arc::clone(self);
                self.runtime.spawn(async move {
                    // Unless the user is in the next room already
                    if !me.room.read().unwrap().room.is_busy() {
                        let _ = me.player().pause().await;
                    }
                });
            }
            self.notify(|cb| cb.on_room_ended(reason.to_string()));
        }
    }

    fn stop_tasks(&self, epoch: u64) {
        let mut tasks = self.tasks.lock().unwrap();
        if epoch < tasks.epoch {
            return;
        }
        tasks.epoch = epoch;
        for handle in tasks.handles.drain(..) {
            handle.abort();
        }
    }

    fn spawn_task(&self, epoch: u64, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock().unwrap();
        if tasks.epoch != epoch {
            return;
        }
        tasks.handles.retain(|h| !h.is_finished());
        tasks.handles.push(self.runtime.spawn(task).abort_handle());
    }

    /// The host left. A transfer it made just before may still be on its way,
    /// and would move us to a new epoch.
    pub fn host_left(self: &Arc<Self>, epoch: u64) {
        let me = Arc::clone(self);
        self.spawn_task(epoch, async move {
            tokio::time::sleep(HOST_LEFT_GRACE).await;
            me.end_room(epoch, "Host left the room");
        });
    }

    /// Start the tasks for our role in the current room
    pub fn start_role(self: &Arc<Self>, epoch: u64) {
        self.stop_tasks(epoch);
        let Some(is_host) = self.in_epoch(epoch, |s| s.is_host()) else {
            return;
        };
        self.clock.lock().unwrap().reset();
        self.target.send_replace(Target::default());
        if is_host {
            self.spawn_task(epoch, Arc::clone(self).host_loop(epoch));
            self.spawn_task(epoch, Arc::clone(self).cider_events());
            let (requests, songs) = mpsc::channel(MAX_QUEUE_REQUESTS);
            *self.queue_requests.lock().unwrap() = Some(requests);
            self.spawn_task(epoch, Arc::clone(self).queue_worker(songs));
        } else {
            self.calibrator.write().unwrap().reset();
            self.spawn_task(epoch, Arc::clone(self).listener_loop(epoch));
            let me = Arc::clone(self);
            let errors = Arc::clone(self);
            let follower = Follower {
                player: Arc::clone(&self.player),
                clock: Arc::clone(&self.clock),
                calibrator: Arc::clone(&self.calibrator),
                on_measure: move |m| me.report_sync(m),
                on_error: move |e| errors.notify(|cb| cb.on_error(e)),
            };
            self.spawn_task(epoch, follower.run(self.target.subscribe()));
        }
    }

    // === Host ===

    /// Wakes the host loop when Cider reports a change (Cider 4)
    async fn cider_events(self: Arc<Self>) {
        use cider_api::v2::Event;
        loop {
            let player = self.player();
            if let Ok(mut events) = player.client().v2().events().await {
                info!("Listening to Cider events");
                let mut last: Option<(f64, Instant)> = None;
                while let Some(Ok(event)) = events.next().await {
                    let relevant = match event {
                        Event::NowPlayingItemChanged(_)
                        | Event::PlaybackStateChanged(_)
                        | Event::TransitionCompleted(_)
                        | Event::QueueChanged(_)
                        | Event::Lagged => true,
                        Event::PlaybackTimeChanged(p) => {
                            let now = (p.current_playback_time, Instant::now());
                            let jumped = last.is_some_and(|(position, at)| {
                                let expected = position + at.elapsed().as_secs_f64();
                                (now.0 - expected).abs() * 1000.0 > JUMP_MS as f64
                            });
                            last = Some(now);
                            jumped && p.is_playing
                        }
                        _ => false,
                    };
                    if relevant {
                        self.poke.notify_one();
                    }
                }
            }
            tokio::time::sleep(EVENT_RECONNECT).await;
        }
    }

    /// A listener wants to add a song. Dropped if too many are waiting.
    pub fn request_song(&self, song_id: String) {
        if let Some(requests) = self.queue_requests.lock().unwrap().as_ref() {
            if requests.try_send(song_id).is_err() {
                warn!("Too many queue requests, dropping one");
            }
        }
    }

    /// Adds requested songs one by one. Cider mixes up the order of songs that
    /// are added right after each other.
    async fn queue_worker(self: Arc<Self>, mut songs: mpsc::Receiver<String>) {
        while let Some(song_id) = songs.recv().await {
            match self.player().add_to_queue(&song_id).await {
                Ok(()) => self.poke.notify_one(),
                Err(e) => warn!("Adding {} to the queue failed: {}", song_id, e),
            }
            tokio::time::sleep(QUEUE_REQUEST_GAP).await;
        }
    }

    /// Watches the host's Cider and tells the room about it
    async fn host_loop(self: Arc<Self>, epoch: u64) {
        info!("Hosting");
        let mut last: Option<(Status, u64)> = None;
        let mut last_queue: Option<Vec<String>> = None;
        let mut failures = 0;

        loop {
            let player = self.player();
            let (status, stamp) = match player.status().await {
                Ok(status) => {
                    failures = 0;
                    (status, current_time_ms())
                }
                Err(e) => {
                    // The room lives on without Cider
                    debug!("Failed to poll Cider: {}", e);
                    failures += 1;
                    match &last {
                        Some(last) if failures < MAX_FAILED_POLLS => last.clone(),
                        _ => (Status::default(), current_time_ms()),
                    }
                }
            };

            if !self.publish_playback(epoch, last.as_ref(), &status, stamp) {
                return;
            }
            last = Some((status, stamp));

            if failures == 0 {
                match player.upcoming().await {
                    Ok(queue) => {
                        let keys: Vec<_> = queue.iter().map(|t| t.song_id.clone()).collect();
                        if last_queue.as_ref() != Some(&keys) {
                            last_queue = Some(keys);
                            self.publish_queue(epoch, queue);
                        }
                    }
                    Err(e) => debug!("Failed to fetch queue: {}", e),
                }
            }

            let gone = self
                .in_epoch(epoch, |s| s.prune_silent(LISTENER_TIMEOUT))
                .unwrap_or_default();
            if !gone.is_empty() {
                info!("Lost contact to {:?}", gone);
                for peer_id in gone {
                    self.notify(|cb| cb.on_participant_left(peer_id));
                }
                self.notify_room_state();
                self.broadcast_room_state(false);
            }

            tokio::select! {
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
                _ = self.poke.notified() => tokio::time::sleep(EVENT_DEBOUNCE).await,
            }
        }
    }

    /// Returns `false` when we are no longer the host of this room
    fn publish_playback(
        &self,
        epoch: u64,
        last: Option<&(Status, u64)>,
        status: &Status,
        stamp: u64,
    ) -> bool {
        let playback = PlaybackInfo {
            is_playing: status.is_playing,
            position_ms: status.position_ms,
            timestamp_ms: stamp,
        };
        let track_changed = last.is_none_or(|(l, _)| l.song_id() != status.song_id());
        let mut messages = Vec::new();
        if track_changed {
            if let Some(track) = &status.track {
                debug!("Track change: {}", track.name);
                messages.push(SyncMessage::TrackChange {
                    track: track.clone(),
                    position_ms: status.position_ms,
                    timestamp_ms: stamp,
                });
            }
        } else if let Some((l, at)) = last {
            let expected = if l.is_playing {
                l.position_ms + stamp.saturating_sub(*at)
            } else {
                l.position_ms
            };
            if l.is_playing == status.is_playing && expected.abs_diff(status.position_ms) > JUMP_MS
            {
                debug!("Seek to {}ms", status.position_ms);
                messages.push(SyncMessage::Seek {
                    position_ms: status.position_ms,
                    timestamp_ms: stamp,
                });
            }
        }

        // Also the sign of life that keeps listeners in the room
        messages.push(SyncMessage::Heartbeat {
            // Nobody else can play a library-only track
            track_id: status
                .song_id()
                .filter(|id| is_shareable(id))
                .map(String::from),
            playback: playback.clone(),
        });

        let sent = self.in_epoch(epoch, |s| {
            s.update_track(status.track.clone());
            s.update_playback(playback);
            for message in messages {
                self.broadcast_to(&s.room_code, message);
            }
        });
        if sent.is_some() && track_changed {
            self.notify(|cb| cb.on_track_changed(status.track.clone().map(TrackInfo::from)));
        }
        sent.is_some()
    }

    fn publish_queue(&self, epoch: u64, mut queue: Vec<crate::sync::TrackInfo>) {
        while serde_json::to_vec(&queue).map_or(0, |v| v.len()) > MAX_QUEUE_BYTES {
            queue.truncate(queue.len() * 3 / 4);
        }
        debug!("Queue update: {} upcoming tracks", queue.len());
        let sent = self.in_epoch(epoch, |s| {
            s.update_queue(queue.clone());
            self.broadcast_to(&s.room_code, SyncMessage::QueueUpdate { queue });
        });
        if sent.is_some() {
            self.notify_room_state();
        }
    }

    /// Announce the transfers we made. Repeated for as long as we are in the
    /// room, for people who missed them; repeats are harmless.
    pub fn announce_transfers(&self) {
        let cell = self.room.read().unwrap();
        let Some(s) = cell.room.state() else { return };
        for (term, new_host) in s.transfers_made() {
            self.broadcast_to(
                &s.room_code,
                SyncMessage::TransferHost {
                    new_host_peer_id: new_host.clone(),
                    term: *term,
                },
            );
        }
    }

    // === Listener ===

    /// Measures the host's clock and notices when the host is gone
    async fn listener_loop(self: Arc<Self>, epoch: u64) {
        let mut sent = 0;
        loop {
            match self.in_epoch(epoch, |s| s.is_heartbeat_stale(HOST_TIMEOUT)) {
                None => return,
                Some(true) => {
                    self.end_room(epoch, "Host disconnected (timeout)");
                    return;
                }
                Some(false) => {}
            }

            let now = current_time_ms();
            self.clock.lock().unwrap().ping_sent(now);
            self.broadcast(SyncMessage::Ping { sent_at_ms: now });
            self.announce_transfers();

            sent += 1;
            tokio::time::sleep(if sent < FIRST_PINGS {
                FIRST_PING_INTERVAL
            } else {
                PING_INTERVAL
            })
            .await;
        }
    }

    fn report_sync(&self, m: Measurement) {
        let latency_ms = self.clock.lock().unwrap().latency_ms();
        let status = {
            let calibrator = self.calibrator.read().unwrap();
            let calibration_pending = calibrator.is_awaiting_measurement();
            SyncStatus {
                drift_ms: m.drift_ms,
                latency_ms,
                elapsed_ms: m.age_ms,
                seek_offset_ms: calibrator.offset_ms(),
                calibration_pending,
                next_calibration_sample: calibration_pending
                    .then(|| calibrator.preview_calibration(m.drift_ms))
                    .flatten(),
                sample_history: calibrator
                    .sample_history()
                    .iter()
                    .map(CalibrationSample::from)
                    .collect(),
            }
        };
        self.notify(|cb| cb.on_sync_status(status));
    }

    // === Joining ===

    /// Look for the host and knock until it answers
    pub fn start_joining(self: &Arc<Self>, epoch: u64, code: String, display_name: String) {
        // Internet discovery
        let signaling = self.signaling.read().unwrap().clone();
        let network = self.network.read().unwrap().clone();
        let local_peer_id = self.local_peer_id();
        let room_code = code.clone();
        self.spawn_task(epoch, async move {
            let Some(network) = network else { return };
            for _ in 0..6 {
                match signaling.poll_room(&room_code).await {
                    Ok(messages) => {
                        let mut addresses: Vec<_> = messages
                            .into_iter()
                            .filter(|m| m.peer_id != local_peer_id)
                            .flat_map(|m| m.addresses)
                            .collect();
                        addresses.sort();
                        addresses.dedup();
                        info!("Signaling returned {} addresses", addresses.len());
                        for address in &addresses {
                            let _ = network.dial_peer(address);
                        }
                    }
                    Err(e) => warn!("Signaling poll failed: {}", e),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });

        let me = Arc::clone(self);
        let room_code = code.clone();
        self.spawn_task(epoch, async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                me.broadcast_to(
                    &room_code,
                    SyncMessage::JoinRequest {
                        display_name: display_name.clone(),
                    },
                );
            }
        });

        let me = Arc::clone(self);
        self.spawn_task(epoch, async move {
            tokio::time::sleep(JOIN_TIMEOUT).await;
            if me.close(epoch).is_some() {
                warn!("No host found for room {}", code);
                // The apps look for "not found" in this message
                me.notify(|cb| cb.on_error(format!("Room {code} not found")));
            }
        });
    }
}
