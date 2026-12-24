//! Session implementation for FFI

use std::future::Future;
use std::sync::{Arc, Mutex, Once, RwLock};
use tokio::runtime::Runtime;
use tracing::{debug, info, warn};

use cider_api::v2::Scope;
use cider_api::{CiderClient, CiderError as CiderApiError};

use super::handlers::handle_network_event;
use super::room_tasks::Shared;
use super::types::*;
use crate::network::{NetworkConfig, NetworkHandle, NetworkManager, RoomCode, SignalingClient};
use crate::player::Player;
use crate::sync::{clean_name, PlaybackInfo, Room, RoomState as InternalRoomState, SyncMessage};

static TRACING_INIT: Once = Once::new();

/// Main session interface
#[derive(uniffi::Object)]
pub struct Session {
    shared: Arc<Shared>,
    config: RwLock<NetworkConfig>,
    /// Serializes creating, joining, leaving and handing over
    room_change: Mutex<()>,
    runtime: Runtime,
}

fn api_error(e: CiderApiError) -> CoreError {
    match e {
        CiderApiError::Unauthorized => CoreError::CiderApiError("Invalid API token".to_string()),
        CiderApiError::NotReachable => CoreError::CiderNotReachable,
        CiderApiError::Http(e) if e.is_connect() || e.is_timeout() => CoreError::CiderNotReachable,
        CiderApiError::Http(e) => CoreError::NetworkError(e.to_string()),
        CiderApiError::Api(msg) => CoreError::CiderApiError(msg),
        e => CoreError::CiderApiError(e.to_string()),
    }
}

#[uniffi::export]
impl Session {
    /// Create a new session
    #[uniffi::constructor]
    pub fn new() -> Self {
        // Initialize tracing once
        TRACING_INIT.call_once(|| {
            // Fails if the app has its own subscriber, which is fine
            let _ = tracing_subscriber::fmt()
                .with_ansi(false) // Disable colors for Xcode console
                .with_target(false) // Cleaner output
                .with_env_filter(
                    tracing_subscriber::EnvFilter::from_default_env()
                        .add_directive("cider_core=debug".parse().unwrap())
                        .add_directive("libp2p_mdns=info".parse().unwrap())
                        .add_directive("libp2p_gossipsub=info".parse().unwrap())
                        .add_directive("hyper_util=off".parse().unwrap())
                        .add_directive("reqwest=off".parse().unwrap())
                        .add_directive("hyper=off".parse().unwrap()),
                )
                .with_writer(std::io::stderr)
                .try_init();
        });

        info!("Initializing cider-core session");
        Self::with(CiderClient::new(), NetworkConfig::default())
    }

    /// Set the Cider API token
    pub fn set_cider_token(&self, token: Option<String>) {
        // Trim whitespace from token (common copy/paste issue)
        let client = match token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        {
            Some(t) => CiderClient::new().with_token(t),
            None => CiderClient::new(),
        };
        *self.shared.player.write().unwrap() = Player::new(client);
    }

    /// Ask the user for access with Cider's own prompt and use the token.
    /// Needs Cider 4. Blocks until the prompt is answered, 30 seconds at most.
    /// Returns the token, so that the app can store it.
    pub fn request_cider_token(&self) -> Result<String, CoreError> {
        let grant = self
            .run(async {
                CiderClient::new()
                    .v2()
                    .request_auth("Cider Together", &[Scope::Playback, Scope::Queue])
                    .await
            })
            .map_err(|e| match (&e, e.code()) {
                (CiderApiError::Unsupported, _) => CoreError::CiderApiError(
                    "This needs Cider 4. Create a token in Cider's settings instead".into(),
                ),
                (CiderApiError::Interrupted(_), _) | (_, Some("AUTH_REQUEST_TIMEOUT")) => {
                    CoreError::CiderApiError("Not approved in time, try again".into())
                }
                (_, Some("AUTH_REQUEST_DENIED")) => {
                    CoreError::CiderApiError("Access was denied in Cider".into())
                }
                _ => api_error(e),
            })?;
        self.set_cider_token(Some(grant.token.clone()));
        Ok(grant.token)
    }

    /// Set the event callback
    pub fn set_callback(&self, callback: Box<dyn SessionCallback>) {
        *self.shared.callback.write().unwrap() = Some(Arc::from(callback));
    }

    /// Set the signaling server URL (e.g., "https://ntfy.sh" or your own server)
    /// Must be called before creating/joining a room
    pub fn set_signaling_url(&self, url: String) {
        *self.shared.signaling.write().unwrap() = SignalingClient::with_url(url);
    }

    /// Set custom bootstrap/relay nodes
    /// Must be called before creating/joining a room
    /// Format: "/ip4/127.0.0.1/tcp/4001/p2p/PEER_ID" or "/ip4/YOUR_IP/tcp/4001/p2p/PEER_ID"
    /// If not set, uses default IPFS bootstrap nodes
    pub fn set_bootstrap_nodes(&self, nodes: Vec<String>) {
        info!("Setting custom bootstrap nodes: {:?}", nodes);
        self.config.write().unwrap().bootstrap_nodes = nodes;
    }

    /// Check if Cider is reachable
    pub fn check_cider_connection(&self) -> Result<(), CoreError> {
        let player = self.shared.player();
        let result = self
            .run(async move { player.client().is_active().await })
            .map_err(api_error);
        match &result {
            Ok(()) => info!("Cider connection OK"),
            Err(e) => warn!("Cider connection failed: {:?}", e),
        }
        result
    }

    /// Get the currently playing track from Cider
    pub fn get_now_playing(&self) -> Result<Option<TrackInfo>, CoreError> {
        Ok(self.get_playback_state()?.track)
    }

    /// Check if Cider is currently playing
    pub fn get_is_playing(&self) -> Result<bool, CoreError> {
        Ok(self.get_playback_state()?.is_playing)
    }

    /// Get playback state (track info + is_playing) in a single call
    pub fn get_playback_state(&self) -> Result<CurrentPlayback, CoreError> {
        let player = self.shared.player();
        let status = self
            .run(async move { player.status().await })
            .map_err(|e| {
                warn!("get_playback_state failed: {:?}", e);
                api_error(e)
            })?;
        Ok(CurrentPlayback {
            track: status.track.map(|t| TrackInfo {
                position_ms: status.position_ms,
                ..TrackInfo::from(t)
            }),
            is_playing: status.is_playing,
        })
    }

    /// Create a new room (become host)
    pub fn create_room(&self, display_name: String) -> Result<String, CoreError> {
        let display_name = clean_name(&display_name);
        let _guard = self.room_change.lock().unwrap();
        self.require_no_room()?;
        let network = self.ensure_network_running()?;

        let room_code = RoomCode::random();
        let code = room_code.as_str().to_string();
        network
            .create_room(&code)
            .map_err(|e| CoreError::NetworkError(e.to_string()))?;

        let state =
            InternalRoomState::new_as_host(code, network.local_peer_id.clone(), display_name);
        let epoch = self.shared.replace_room(Room::Active(state));
        self.shared.notify_room_state();
        self.shared.start_role(epoch);

        info!("Created room: {}", room_code);
        Ok(room_code.to_string())
    }

    /// Join an existing room
    pub fn join_room(&self, room_code: String, display_name: String) -> Result<(), CoreError> {
        let display_name = clean_name(&display_name);
        let _guard = self.room_change.lock().unwrap();
        self.require_no_room()?;
        let code = RoomCode::parse(&room_code)
            .ok_or_else(|| CoreError::NetworkError("Invalid room code".to_string()))?;
        let network = self.ensure_network_running()?;

        // Before the network joins, so that no answer comes too early
        let epoch = self.shared.replace_room(Room::Joining {
            room_code: code.as_str().to_string(),
            display_name: display_name.clone(),
        });
        if let Err(e) = network.join_room(code.as_str()) {
            self.shared.leave();
            return Err(CoreError::NetworkError(e.to_string()));
        }
        self.shared
            .start_joining(epoch, code.as_str().to_string(), display_name);

        info!("Joining room: {}", code);
        Ok(())
    }

    /// Leave the current room
    pub fn leave_room(&self) -> Result<(), CoreError> {
        let _guard = self.room_change.lock().unwrap();
        if !self.shared.leave() {
            return Err(CoreError::NotInRoom);
        }
        self.shared.notify(|cb| cb.on_disconnected());
        info!("Left room");
        Ok(())
    }

    /// Transfer host to another peer
    pub fn transfer_host(&self, peer_id: String) -> Result<(), CoreError> {
        let _guard = self.room_change.lock().unwrap();
        let epoch = {
            let mut cell = self.shared.room.write().unwrap();
            let state = cell.room.state_mut().ok_or(CoreError::NotInRoom)?;
            if !state.is_host() {
                return Err(CoreError::NotHost);
            }
            state
                .begin_transfer(&peer_id)
                .ok_or_else(|| CoreError::NetworkError("Peer not found".to_string()))?;
            cell.epoch += 1;
            cell.epoch
        };
        // Right now, in case the user leaves next
        self.shared.announce_transfers();
        self.shared.start_role(epoch);
        self.shared.notify_room_state();
        Ok(())
    }

    /// Sync play command (host only)
    pub fn sync_play(&self) -> Result<(), CoreError> {
        self.host_command(|p| async move { p.play().await })
    }

    /// Sync pause command (host only)
    pub fn sync_pause(&self) -> Result<(), CoreError> {
        self.host_command(|p| async move { p.pause().await })
    }

    /// Sync seek command (host only)
    pub fn sync_seek(&self, position_ms: u64) -> Result<(), CoreError> {
        self.host_command(move |p| async move { p.seek_ms(position_ms).await })
    }

    /// Sync next command (host only)
    pub fn sync_next(&self) -> Result<(), CoreError> {
        self.host_command(|p| async move { p.next().await })
    }

    /// Sync previous command (host only)
    pub fn sync_previous(&self) -> Result<(), CoreError> {
        self.host_command(|p| async move { p.previous().await })
    }

    /// Request adding a song to the shared queue.
    /// If host, adds directly to Cider's queue via play_later.
    /// If listener, sends a QueueAdd request to the host.
    pub fn request_queue_add(&self, song_id: String) -> Result<(), CoreError> {
        let (is_host, requested_by) = self
            .shared
            .with_state(|s| (s.is_host(), s.local_peer_id.clone()))
            .ok_or(CoreError::NotInRoom)?;
        if is_host {
            self.host_command(|p| async move { p.add_to_queue(&song_id).await })
        } else {
            self.shared.broadcast(SyncMessage::QueueAdd {
                song_id,
                requested_by,
            });
            Ok(())
        }
    }

    /// Get current room state
    pub fn get_room_state(&self) -> Option<RoomState> {
        let cell = self.shared.room.read().unwrap();
        cell.room.state().map(RoomState::from)
    }

    /// Check if we are the host
    pub fn is_host(&self) -> bool {
        let cell = self.shared.room.read().unwrap();
        cell.room.state().is_some_and(|s| s.is_host())
    }

    /// Check if we are in a room
    pub fn is_in_room(&self) -> bool {
        self.shared.room.read().unwrap().room.is_active()
    }

    /// Broadcast current playback state to room (for host heartbeat)
    pub fn broadcast_playback(
        &self,
        track: Option<TrackInfo>,
        is_playing: bool,
        position_ms: u64,
    ) -> Result<(), CoreError> {
        self.require_host()?;
        self.shared.broadcast(SyncMessage::Heartbeat {
            track_id: track.map(|t| t.song_id),
            playback: PlaybackInfo {
                is_playing,
                position_ms,
                timestamp_ms: current_time_ms(),
            },
        });
        Ok(())
    }

    /// Broadcast track change to room (for host when track changes)
    pub fn broadcast_track_change(
        &self,
        track: TrackInfo,
        position_ms: u64,
    ) -> Result<(), CoreError> {
        self.require_host()?;
        let track = crate::sync::TrackInfo::from(&track);
        self.shared
            .with_state(|s| s.update_track(Some(track.clone())));
        self.shared.broadcast(SyncMessage::TrackChange {
            track,
            position_ms,
            timestamp_ms: current_time_ms(),
        });
        Ok(())
    }
}

impl Session {
    /// Session for a specific Cider and network setup
    pub(crate) fn with(client: CiderClient, config: NetworkConfig) -> Self {
        let runtime = Runtime::new().expect("Failed to create tokio runtime");
        let shared = Shared::new(Player::new(client), runtime.handle().clone());
        Self {
            shared: Arc::new(shared),
            config: RwLock::new(config),
            room_change: Mutex::new(()),
            runtime,
        }
    }

    /// Wait for Cider. No lock may be held here.
    fn run<T>(&self, f: impl Future<Output = T>) -> T {
        self.runtime.block_on(f)
    }

    fn require_no_room(&self) -> Result<(), CoreError> {
        match self.shared.room.read().unwrap().room.is_busy() {
            true => Err(CoreError::AlreadyInRoom),
            false => Ok(()),
        }
    }

    fn require_host(&self) -> Result<(), CoreError> {
        match self.shared.with_state(|s| s.is_host()) {
            None => Err(CoreError::NotInRoom),
            Some(false) => Err(CoreError::NotHost),
            Some(true) => Ok(()),
        }
    }

    /// Control the host's Cider. The host loop picks up the result and tells
    /// the listeners what really happened.
    fn host_command<F, Fut>(&self, f: F) -> Result<(), CoreError>
    where
        F: FnOnce(Player) -> Fut,
        Fut: Future<Output = Result<(), CiderApiError>>,
    {
        self.require_host()?;
        let result = self.run(f(self.shared.player())).map_err(api_error);
        self.shared.poke.notify_one();
        if let Err(e) = &result {
            // The apps call this from buttons and do not look at the result
            self.shared.notify(|cb| cb.on_error(e.to_string()));
        }
        result
    }

    /// Ensure the network is running, start it if not. Call with `room_change` locked.
    pub(crate) fn ensure_network_running(&self) -> Result<NetworkHandle, CoreError> {
        if let Some(network) = self.shared.network.read().unwrap().as_ref() {
            return Ok(network.clone());
        }

        let config = self.config.read().unwrap().clone();
        let error = |e: crate::network::NetworkError| CoreError::NetworkError(e.to_string());
        let manager = NetworkManager::with_config(config).map_err(error)?;
        let (handle, mut events) = self.run(async { manager.start() }).map_err(error)?;
        *self.shared.network.write().unwrap() = Some(handle.clone());

        let shared = Arc::clone(&self.shared);
        self.runtime.spawn(async move {
            while let Some(event) = events.recv().await {
                handle_network_event(&shared, event);
            }
            debug!("Network stopped");
        });
        Ok(handle)
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}
