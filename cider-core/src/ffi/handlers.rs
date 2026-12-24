//! Network event and sync message handlers
//!
//! Nothing in here waits for Cider: handlers update the room and, for a
//! listener, the target that the follower task works towards.

use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info, warn};

use super::room_tasks::Shared;
use super::types::{current_time_ms, Participant, PlaybackState, RoomState, TrackInfo};
use crate::network::NetworkEvent;
use crate::player::is_shareable;
use crate::sync::{
    clean_name, Participant as InternalParticipant, PlaybackInfo, Room,
    RoomState as InternalRoomState, SyncMessage, UNKNOWN_NAME,
};

/// Handle a network event
pub(super) fn handle_network_event(shared: &Arc<Shared>, event: NetworkEvent) {
    match event {
        NetworkEvent::Ready { peer_id } => {
            info!("Network ready with peer ID: {}", peer_id);
        }

        NetworkEvent::PeerSubscribed { room_code, peer_id } => {
            if is_host_of(shared, &room_code) {
                greet(shared, &peer_id);
            }
        }

        NetworkEvent::PeerUnsubscribed { room_code, peer_id } => {
            handle_peer_left(shared, &room_code, &peer_id);
        }

        NetworkEvent::Message {
            room_code,
            from,
            seq,
            message,
        } => {
            if shared.room.read().unwrap().room.code() == Some(&room_code) {
                handle_sync_message(shared, from, seq, message);
            }
        }

        NetworkEvent::Error(e) => {
            warn!("Network error: {}", e);
            shared.notify(|cb| cb.on_error(e));
        }

        NetworkEvent::ListeningAddresses { addresses } => shared.publish_addresses(addresses),

        NetworkEvent::BootstrapStatus {
            connected_bootstrap_nodes,
            total_bootstrap_nodes,
            relay_connections,
            dht_ready,
        } => {
            info!(
                "Bootstrap status: {}/{} nodes, {} relays, DHT ready: {}",
                connected_bootstrap_nodes, total_bootstrap_nodes, relay_connections, dht_ready
            );
        }
    }
}

fn is_host_of(shared: &Shared, room_code: &str) -> bool {
    let cell = shared.room.read().unwrap();
    cell.room
        .state()
        .is_some_and(|s| s.is_host() && s.room_code == room_code)
}

/// Host: make sure a peer is in the list and knows the state of the room
fn greet(shared: &Arc<Shared>, peer_id: &str) {
    let is_new = shared.with_state(|s| {
        let is_new = !s.participants.contains_key(peer_id);
        if is_new {
            info!("New listener: {}", peer_id);
            s.add_participant(InternalParticipant {
                peer_id: peer_id.to_string(),
                display_name: UNKNOWN_NAME.to_string(),
                is_host: false,
            });
        }
        is_new
    });
    if is_new == Some(true) {
        shared.notify(|cb| {
            cb.on_participant_joined(Participant {
                peer_id: peer_id.to_string(),
                display_name: UNKNOWN_NAME.to_string(),
                is_host: false,
            })
        });
        shared.notify_room_state();
    }
    shared.broadcast_room_state(true);
}

fn handle_peer_left(shared: &Arc<Shared>, room_code: &str, peer_id: &str) {
    enum Left {
        Host(u64),
        Other { we_are_host: bool },
    }
    let left = {
        let mut cell = shared.room.write().unwrap();
        let epoch = cell.epoch;
        match cell.room.state_mut() {
            Some(s) if s.room_code == room_code => {
                if s.host_peer_id == peer_id {
                    Some(Left::Host(epoch))
                } else {
                    s.remove_participant(peer_id).map(|_| Left::Other {
                        we_are_host: s.is_host(),
                    })
                }
            }
            _ => None,
        }
    };
    match left {
        Some(Left::Host(epoch)) => shared.host_left(epoch),
        Some(Left::Other { we_are_host }) => {
            info!("Peer left room: {}", peer_id);
            shared.notify(|cb| cb.on_participant_left(peer_id.to_string()));
            shared.notify_room_state();
            if we_are_host {
                shared.broadcast_room_state(false);
            }
        }
        None => {}
    }
}

/// Handle a sync message. `from` is the verified author.
fn handle_sync_message(shared: &Arc<Shared>, from: String, seq: Option<u64>, message: SyncMessage) {
    // What only a host sends. A host that handed over keeps sending the rest,
    // which must not hide from us that we missed the transfer.
    let as_host = matches!(
        message,
        SyncMessage::RoomState { .. }
            | SyncMessage::Heartbeat { .. }
            | SyncMessage::TrackChange { .. }
            | SyncMessage::Play { .. }
            | SyncMessage::Pause { .. }
            | SyncMessage::Seek { .. }
            | SyncMessage::QueueUpdate { .. }
            | SyncMessage::Pong { .. }
    );
    // Everything a participant sends shows that it is still there
    let (from_host, we_are_host) = shared
        .with_state(|s| {
            let from_host = s.host_peer_id == from && !s.is_host();
            if from_host && as_host {
                s.touch_host();
            }
            let known = s.touch_participant(&from);
            (from_host, s.is_host().then_some(known))
        })
        .unwrap_or((false, None));

    match message {
        // === From listeners to the host ===
        SyncMessage::JoinRequest { display_name } => {
            if we_are_host.is_some() {
                handle_join_request(shared, from, display_name);
            }
        }

        // Only the host's clock matters
        SyncMessage::Ping { sent_at_ms } => {
            if let Some(known) = we_are_host {
                if !known {
                    // We dropped this listener while it was unreachable
                    greet(shared, &from);
                }
                shared.broadcast(SyncMessage::Pong {
                    ping_sent_at_ms: sent_at_ms,
                    received_at_ms: current_time_ms(),
                });
            }
        }

        SyncMessage::QueueAdd { song_id, .. } => {
            if we_are_host != Some(true) || !is_shareable(&song_id) {
                return;
            }
            info!("QueueAdd: {} requested by {}", song_id, from);
            shared.request_song(song_id);
        }

        // === Authority ===
        SyncMessage::RoomState {
            room_code,
            host_peer_id,
            participants,
            current_track,
            playback,
            term,
        } => {
            // A room state speaks for its author only
            if from != host_peer_id {
                warn!(
                    "Ignoring RoomState for {} written by {}",
                    host_peer_id, from
                );
                return;
            }
            let snapshot = Snapshot {
                participants,
                current_track,
                playback,
                term,
            };
            if from_host {
                update_room(shared, &from, seq, snapshot);
            } else {
                enter_room(shared, &room_code, from, seq, snapshot);
            }
        }

        SyncMessage::TransferHost {
            new_host_peer_id,
            term,
        } => handle_transfer(shared, &from, new_host_peer_id, term),

        // === From the host only ===
        _ if !from_host => debug!("Ignoring message from non-host {}", from),

        SyncMessage::ParticipantJoined(p) => {
            shared.with_state(|s| s.add_participant(p.clone()));
            shared.notify(|cb| cb.on_participant_joined(Participant::from(&p)));
            shared.notify_room_state();
        }

        SyncMessage::ParticipantLeft { peer_id } => {
            shared.with_state(|s| s.remove_participant(&peer_id));
            shared.notify(|cb| cb.on_participant_left(peer_id));
            shared.notify_room_state();
        }

        SyncMessage::Play {
            track,
            position_ms,
            timestamp_ms,
        } => follow(
            shared,
            &from,
            seq,
            Update::command(Some(track), Some(true), position_ms, timestamp_ms),
        ),

        SyncMessage::TrackChange {
            track,
            position_ms,
            timestamp_ms,
        } => follow(
            shared,
            &from,
            seq,
            Update::command(Some(track), None, position_ms, timestamp_ms),
        ),

        SyncMessage::Pause {
            position_ms,
            timestamp_ms,
        } => follow(
            shared,
            &from,
            seq,
            Update::command(None, Some(false), position_ms, timestamp_ms),
        ),

        SyncMessage::Seek {
            position_ms,
            timestamp_ms,
        } => follow(
            shared,
            &from,
            seq,
            Update::command(None, None, position_ms, timestamp_ms),
        ),

        SyncMessage::Heartbeat { track_id, playback } => follow(
            shared,
            &from,
            seq,
            Update {
                track: Track::Id(track_id),
                is_playing: Some(playback.is_playing),
                position_ms: playback.position_ms,
                timestamp_ms: playback.timestamp_ms,
                command: false,
            },
        ),

        SyncMessage::Pong {
            ping_sent_at_ms,
            received_at_ms,
        } => {
            let mut clock = shared.clock.lock().unwrap();
            if let Some(rtt) = clock.pong_received(ping_sent_at_ms, received_at_ms) {
                debug!("Round trip to host: {}ms", rtt);
            }
        }

        SyncMessage::QueueUpdate { queue } => {
            let fresh = shared.with_state(|s| {
                let fresh = s.queue_order.accept(&from, seq);
                if fresh {
                    s.update_queue(queue);
                }
                fresh
            });
            if fresh == Some(true) {
                shared.notify_room_state();
            }
        }

        SyncMessage::JoinResponse { .. } => {}
    }
}

fn handle_join_request(shared: &Arc<Shared>, from: String, display_name: String) {
    let is_new = shared.with_state(|s| {
        let is_new = !s.participants.contains_key(&from);
        info!("Join request from {} (new: {})", from, is_new);
        s.add_participant(InternalParticipant {
            peer_id: from.clone(),
            display_name: clean_name(&display_name),
            is_host: false,
        });
        (is_new, s.participants.get(&from).map(Participant::from))
    });
    if let Some((true, Some(participant))) = is_new {
        shared.notify(|cb| cb.on_participant_joined(participant));
    }
    shared.notify_room_state();
    shared.broadcast_room_state(true);
}

struct Snapshot {
    participants: Vec<InternalParticipant>,
    current_track: Option<crate::sync::TrackInfo>,
    playback: PlaybackInfo,
    term: u64,
}

/// We are joining and a host answered
fn enter_room(
    shared: &Arc<Shared>,
    code: &str,
    host: String,
    seq: Option<u64>,
    snapshot: Snapshot,
) {
    let epoch = {
        let mut cell = shared.room.write().unwrap();
        let display_name = match &cell.room {
            Room::Joining {
                room_code,
                display_name,
            } if room_code == code => display_name.clone(),
            _ => return,
        };
        info!("Admitted to room by {}", host);
        cell.room = Room::Active(InternalRoomState::new_as_listener(
            code.to_string(),
            shared.local_peer_id(),
            display_name,
            host.clone(),
            snapshot.term,
        ));
        cell.epoch += 1;
        cell.epoch
    };
    shared.start_role(epoch);
    update_room(shared, &host, seq, snapshot);
    shared.notify(|cb| cb.on_connected());
}

/// A new snapshot from our host
fn update_room(shared: &Arc<Shared>, host: &str, seq: Option<u64>, snapshot: Snapshot) {
    let introduce = shared.with_state(|s| {
        s.catch_up(host, snapshot.term);
        if s.roster_order.accept(host, seq) {
            s.set_participants(snapshot.participants);
        }
        s.needs_introduction().then(|| s.local_name.clone())
    });
    // The host does not know us (yet, or any more)
    if let Some(Some(display_name)) = introduce {
        shared.broadcast(SyncMessage::JoinRequest { display_name });
    }
    shared.notify_room_state();

    let PlaybackInfo {
        is_playing,
        position_ms,
        timestamp_ms,
    } = snapshot.playback;
    // `timestamp_ms` is 0 until the host has looked at its Cider
    if timestamp_ms > 0 {
        follow(
            shared,
            host,
            seq,
            Update {
                track: Track::Full(snapshot.current_track),
                is_playing: Some(is_playing),
                position_ms,
                timestamp_ms,
                command: false,
            },
        );
    }
}

fn handle_transfer(shared: &Arc<Shared>, from: &str, new_host: String, term: u64) {
    let new_epoch = {
        let mut cell = shared.room.write().unwrap();
        let changed = cell
            .room
            .state_mut()
            .is_some_and(|s| s.accept_transfer(from, new_host, term));
        if changed {
            cell.epoch += 1;
        }
        changed.then_some(cell.epoch)
    };
    if let Some(epoch) = new_epoch {
        info!("The host has changed");
        shared.start_role(epoch);
        shared.notify_room_state();
        // Only does something if the new host is us
        shared.broadcast_room_state(false);
    }
}

enum Track {
    Unchanged,
    /// Heartbeats carry only the ID
    Id(Option<String>),
    Full(Option<crate::sync::TrackInfo>),
}

struct Update {
    track: Track,
    is_playing: Option<bool>,
    position_ms: u64,
    timestamp_ms: u64,
    command: bool,
}

impl Update {
    fn command(
        track: Option<crate::sync::TrackInfo>,
        is_playing: Option<bool>,
        position_ms: u64,
        timestamp_ms: u64,
    ) -> Self {
        Self {
            track: track.map_or(Track::Unchanged, |t| Track::Full(Some(t))),
            is_playing,
            position_ms,
            timestamp_ms,
            command: true,
        }
    }
}

/// Listener: take over what the host is doing
fn follow(shared: &Arc<Shared>, host: &str, seq: Option<u64>, update: Update) {
    let Update {
        track,
        is_playing,
        position_ms,
        timestamp_ms,
        command,
    } = update;

    let result = shared.with_state(|s| {
        if !s.playback_order.accept(host, seq) {
            return None;
        }
        let old = s.current_track.clone();
        let old_id = old.as_ref().map(|t| t.song_id.clone());
        let mut missing = false;
        match track {
            Track::Unchanged => {}
            Track::Full(track) => s.update_track(track),
            Track::Id(None) => s.update_track(None),
            Track::Id(Some(id)) => {
                if old_id.as_ref() != Some(&id) {
                    // We missed the track change, ask for the details
                    missing = true;
                    s.update_track(Some(crate::sync::TrackInfo {
                        song_id: id,
                        name: String::new(),
                        artist: String::new(),
                        album: String::new(),
                        artwork_url: String::new(),
                        duration_ms: 0,
                    }));
                } else {
                    missing = s.current_track.as_ref().is_some_and(|t| t.name.is_empty());
                }
            }
        }
        s.update_playback(PlaybackInfo {
            is_playing: is_playing.unwrap_or(s.playback.is_playing),
            position_ms,
            timestamp_ms,
        });
        // The name of the same song can arrive later than its ID
        let shown = |t: &crate::sync::TrackInfo| (t.song_id.clone(), t.name.clone());
        let changed = s.current_track.as_ref().map(shown) != old.as_ref().map(shown);
        Some((
            s.current_track.clone(),
            s.playback.clone(),
            changed || (command && s.current_track.is_some()),
            missing.then(|| s.local_name.clone()),
        ))
    });
    let Some(Some((track, playback, track_news, ask))) = result else {
        return;
    };

    shared.target.send_modify(|t| {
        t.song_id = track.as_ref().map(|t| t.song_id.clone());
        t.name = track.as_ref().map(|t| t.name.clone()).unwrap_or_default();
        t.duration_ms = track.as_ref().map_or(0, |t| t.duration_ms);
        t.is_playing = playback.is_playing;
        t.position_ms = playback.position_ms;
        t.stamped_ms = playback.timestamp_ms;
        t.received = Some(Instant::now());
        t.command += u64::from(command);
    });

    if let Some(display_name) = ask {
        // The host answers a join request with the full state
        shared.broadcast(SyncMessage::JoinRequest { display_name });
    } else if track_news {
        shared.notify(|cb| cb.on_track_changed(track.map(TrackInfo::from)));
    }
    shared.notify(|cb| cb.on_playback_changed(PlaybackState::from(&playback)));
}

impl Shared {
    /// Tell the UI about the room as it is now
    pub(super) fn notify_room_state(&self) {
        let state = {
            let cell = self.room.read().unwrap();
            cell.room.state().map(RoomState::from)
        };
        if let Some(state) = state {
            self.notify(|cb| cb.on_room_state_changed(state));
        }
    }
}
