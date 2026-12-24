//! Room State Management
//!
//! The rules for who is host and which messages count are model-checked, see
//! `formal/RoomProtocol.tla`. Keep the two in step.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::protocol::{Participant, PlaybackInfo, TrackInfo};

/// Name shown for a peer that has not introduced itself yet
pub const UNKNOWN_NAME: &str = "?";

/// Least time between attempts to introduce ourselves to the host
const INTRODUCTION_GAP: Duration = Duration::from_secs(1);

/// Longest display name we keep from another peer
const MAX_NAME_CHARS: usize = 64;

/// How many transfers ahead of ours we are willing to buffer
const MAX_TERM_GAP: u64 = 8;

/// Bound on buffered transfers, so a misbehaving peer cannot grow memory
const MAX_PENDING_TRANSFERS: usize = 64;

/// A name that can be shown and is not mistaken for `UNKNOWN_NAME`
pub fn clean_name(name: &str) -> String {
    match name.trim() {
        "" | UNKNOWN_NAME => "Listener".to_string(),
        name => name.chars().take(MAX_NAME_CHARS).collect(),
    }
}

/// Drops messages that are older than one already handled.
///
/// Sequence numbers come from gossipsub: they are signed and strictly
/// increasing per author, so this also works with peers on older versions.
#[derive(Debug, Clone, Default)]
pub struct SeqFilter(HashMap<String, u64>);

impl SeqFilter {
    /// Whether the message is newer than everything seen from this author.
    /// Messages without a sequence number are always accepted.
    pub fn accept(&mut self, author: &str, seq: Option<u64>) -> bool {
        let Some(seq) = seq else { return true };
        match self.0.get_mut(author) {
            Some(last) if seq <= *last => false,
            Some(last) => {
                *last = seq;
                true
            }
            None => {
                self.0.insert(author.to_string(), seq);
                true
            }
        }
    }
}

/// Current state of the room
#[derive(Debug, Clone)]
pub struct RoomState {
    /// Room code for sharing
    pub room_code: String,
    /// Our peer ID
    pub local_peer_id: String,
    /// Our display name
    pub local_name: String,
    /// Current host's peer ID
    pub host_peer_id: String,
    /// Number of host transfers so far
    pub term: u64,
    /// All participants including ourselves
    pub participants: HashMap<String, Participant>,
    /// Currently playing track
    pub current_track: Option<TrackInfo>,
    /// Current playback state
    pub playback: PlaybackInfo,
    /// Upcoming tracks in the shared queue
    pub queue: Vec<TrackInfo>,
    /// When we last heard from the host
    pub last_heartbeat: Instant,
    /// Ordering of playback messages, per author
    pub playback_order: SeqFilter,
    /// Ordering of participant lists, per author
    pub roster_order: SeqFilter,
    /// Ordering of queue updates, per author
    pub queue_order: SeqFilter,
    /// When we last heard from each participant (used by the host)
    last_seen: HashMap<String, Instant>,
    /// Transfers that arrived before the one they build on:
    /// `(author, term) -> new host`
    pending_transfers: HashMap<(String, u64), String>,
    /// Transfers we made ourselves: `(term, new host)`, oldest first
    transfers_made: Vec<(u64, String)>,
    last_introduction: Option<Instant>,
}

impl RoomState {
    fn new(room_code: String, local_peer_id: String, local_name: String, host: String) -> Self {
        Self {
            room_code,
            local_peer_id,
            local_name,
            host_peer_id: host,
            term: 0,
            participants: HashMap::new(),
            current_track: None,
            playback: PlaybackInfo {
                is_playing: false,
                position_ms: 0,
                timestamp_ms: 0,
            },
            queue: Vec::new(),
            last_heartbeat: Instant::now(),
            playback_order: SeqFilter::default(),
            roster_order: SeqFilter::default(),
            queue_order: SeqFilter::default(),
            last_seen: HashMap::new(),
            pending_transfers: HashMap::new(),
            transfers_made: Vec::new(),
            last_introduction: None,
        }
    }

    /// Create a new room state for a host
    pub fn new_as_host(room_code: String, local_peer_id: String, display_name: String) -> Self {
        let mut state = Self::new(
            room_code,
            local_peer_id.clone(),
            display_name.clone(),
            local_peer_id.clone(),
        );
        state.add_participant(Participant {
            peer_id: local_peer_id,
            display_name,
            is_host: true,
        });
        state
    }

    /// Create the state of a listener that was just admitted by `host`
    pub fn new_as_listener(
        room_code: String,
        local_peer_id: String,
        display_name: String,
        host: String,
        term: u64,
    ) -> Self {
        let mut state = Self::new(room_code, local_peer_id, display_name, host);
        state.term = term;
        state
    }

    /// Check if we are the host
    pub fn is_host(&self) -> bool {
        self.local_peer_id == self.host_peer_id
    }

    /// Get list of participants (host first, then others sorted by display name)
    pub fn participant_list(&self) -> Vec<&Participant> {
        let mut list: Vec<&Participant> = self.participants.values().collect();
        list.sort_by_cached_key(|p| (!p.is_host, p.display_name.to_lowercase(), p.peer_id.clone()));
        list
    }

    /// Add or update a participant. The host flag always follows
    /// `host_peer_id`, whatever the sender claims.
    pub fn add_participant(&mut self, mut participant: Participant) {
        participant.is_host = participant.peer_id == self.host_peer_id;
        if participant.display_name.chars().count() > MAX_NAME_CHARS {
            participant.display_name = participant
                .display_name
                .chars()
                .take(MAX_NAME_CHARS)
                .collect();
        }
        self.last_seen
            .insert(participant.peer_id.clone(), Instant::now());
        self.participants
            .insert(participant.peer_id.clone(), participant);
    }

    /// Remove a participant
    pub fn remove_participant(&mut self, peer_id: &str) -> Option<Participant> {
        self.last_seen.remove(peer_id);
        self.participants.remove(peer_id)
    }

    /// Replace the participant list with the host's
    pub fn set_participants(&mut self, participants: Vec<Participant>) {
        self.participants.clear();
        self.last_seen.clear();
        for p in participants {
            self.add_participant(p);
        }
    }

    /// Whether the host knows us, and by our name
    pub fn is_introduced(&self) -> bool {
        self.participants
            .get(&self.local_peer_id)
            .is_some_and(|p| p.display_name != UNKNOWN_NAME)
    }

    /// Whether to introduce ourselves now. Not more often than once a second,
    /// because the host answers every introduction to the whole room.
    pub fn needs_introduction(&mut self) -> bool {
        let due = self
            .last_introduction
            .is_none_or(|at| at.elapsed() > INTRODUCTION_GAP);
        if self.is_introduced() || !due {
            return false;
        }
        self.last_introduction = Some(Instant::now());
        true
    }

    /// Note that a participant is alive. Returns `false` if it is not in the list.
    pub fn touch_participant(&mut self, peer_id: &str) -> bool {
        match self.last_seen.get_mut(peer_id) {
            Some(seen) => {
                *seen = Instant::now();
                true
            }
            None => false,
        }
    }

    /// Remove everybody but ourselves who has been silent for longer than `timeout`
    pub fn prune_silent(&mut self, timeout: Duration) -> Vec<String> {
        let gone: Vec<String> = self
            .last_seen
            .iter()
            .filter(|(id, seen)| **id != self.local_peer_id && seen.elapsed() > timeout)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &gone {
            self.remove_participant(id);
        }
        gone
    }

    fn set_host(&mut self, peer_id: String, term: u64) {
        self.host_peer_id = peer_id.clone();
        self.term = term;
        self.last_heartbeat = Instant::now();
        // The participant list may lag behind the transfer
        self.participants
            .entry(peer_id.clone())
            .or_insert_with(|| Participant {
                peer_id: peer_id.clone(),
                display_name: UNKNOWN_NAME.to_string(),
                is_host: true,
            });
        // Give everybody a full timeout to show up at the new host
        for id in self.participants.keys() {
            self.last_seen.insert(id.clone(), Instant::now());
        }
        for p in self.participants.values_mut() {
            p.is_host = p.peer_id == peer_id;
        }
    }

    /// Hand the room over to another participant (we must be the host).
    /// Returns the term to announce.
    pub fn begin_transfer(&mut self, new_host: &str) -> Option<u64> {
        if !self.is_host()
            || new_host == self.local_peer_id
            || !self.participants.contains_key(new_host)
        {
            return None;
        }
        self.set_host(new_host.to_string(), self.term + 1);
        self.transfers_made.push((self.term, new_host.to_string()));
        // Nobody follows a transfer that is further behind
        if self.transfers_made.len() > MAX_TERM_GAP as usize {
            self.transfers_made.remove(0);
        }
        Some(self.term)
    }

    /// Transfers we made, to repeat them for people who missed one
    pub fn transfers_made(&self) -> &[(u64, String)] {
        &self.transfers_made
    }

    /// Our host says which term it is in. It is ahead of us if the role went
    /// away from it and back without us noticing.
    pub fn catch_up(&mut self, host: &str, term: u64) {
        if host == self.host_peer_id && !self.is_host() && term > self.term {
            self.term = term;
            self.settle_transfers();
        }
    }

    /// Handle a transfer announced by `from`. Returns `true` if the host changed.
    ///
    /// A transfer counts only if its author was the host of the term before
    /// it. One that arrives early is kept until its predecessor shows up; one
    /// that arrives late or twice is ignored.
    pub fn accept_transfer(&mut self, from: &str, new_host: String, term: u64) -> bool {
        // 1.2.0 and older: no term, the best we can do is check the author
        if term == 0 {
            if from != self.host_peer_id || self.is_host() {
                return false;
            }
            self.set_host(new_host, self.term + 1);
            self.settle_transfers();
            return true;
        }

        if term <= self.term || term > self.term + MAX_TERM_GAP {
            return false;
        }
        if self.pending_transfers.len() < MAX_PENDING_TRANSFERS || from == self.host_peer_id {
            self.pending_transfers
                .insert((from.to_string(), term), new_host);
        }

        let before = self.term;
        self.settle_transfers();
        self.term != before
    }

    /// Apply buffered transfers that continue from where we are
    fn settle_transfers(&mut self) {
        while let Some(next) = self
            .pending_transfers
            .remove(&(self.host_peer_id.clone(), self.term + 1))
        {
            self.set_host(next, self.term + 1);
        }
        let current = self.term;
        self.pending_transfers.retain(|(_, t), _| *t > current);
    }

    /// Update playback state
    pub fn update_playback(&mut self, playback: PlaybackInfo) {
        self.playback = playback;
    }

    /// Update current track
    pub fn update_track(&mut self, track: Option<TrackInfo>) {
        self.current_track = track;
    }

    /// Update the shared queue
    pub fn update_queue(&mut self, queue: Vec<TrackInfo>) {
        self.queue = queue;
    }

    /// Note that the host is alive
    pub fn touch_host(&mut self) {
        self.last_heartbeat = Instant::now();
    }

    /// Check if heartbeat is stale (host might be disconnected)
    pub fn is_heartbeat_stale(&self, timeout: Duration) -> bool {
        self.last_heartbeat.elapsed() > timeout
    }
}

/// Represents the room we're in (or not)
#[derive(Debug, Default)]
pub enum Room {
    /// Not in any room
    #[default]
    None,
    /// Joining a room (waiting for response)
    Joining {
        room_code: String,
        display_name: String,
    },
    /// In an active room
    Active(RoomState),
}

impl Room {
    /// Check if we're in an active room
    pub fn is_active(&self) -> bool {
        matches!(self, Room::Active(_))
    }

    /// Check if we're in any room-related state (joining or active)
    pub fn is_busy(&self) -> bool {
        !matches!(self, Room::None)
    }

    /// Code of the room we are in or joining
    pub fn code(&self) -> Option<&str> {
        match self {
            Room::None => None,
            Room::Joining { room_code, .. } => Some(room_code),
            Room::Active(state) => Some(&state.room_code),
        }
    }

    /// Get the active room state if we're in one
    pub fn state(&self) -> Option<&RoomState> {
        match self {
            Room::Active(state) => Some(state),
            _ => None,
        }
    }

    /// Get mutable reference to active room state
    pub fn state_mut(&mut self) -> Option<&mut RoomState> {
        match self {
            Room::Active(state) => Some(state),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};

    fn person(id: &str) -> Participant {
        Participant {
            peer_id: id.into(),
            display_name: id.into(),
            is_host: false,
        }
    }

    fn listener(me: &str, host: &str) -> RoomState {
        let mut s =
            RoomState::new_as_listener("ABCDEFGH".into(), me.into(), me.into(), host.into(), 0);
        s.set_participants(["a", "b", "c", "d"].map(person).to_vec());
        s
    }

    #[test]
    fn transfer_needs_the_current_host() {
        let mut c = listener("c", "a");
        assert!(!c.accept_transfer("m", "m".into(), 1));
        assert!(!c.accept_transfer("m", "m".into(), 0));
        assert_eq!(c.host_peer_id, "a");
        assert!(c.accept_transfer("a", "b".into(), 1));
        assert_eq!((c.host_peer_id.as_str(), c.term), ("b", 1));
        assert!(c.participants["b"].is_host && !c.participants["a"].is_host);
    }

    #[test]
    fn late_duplicate_transfer_is_ignored() {
        let mut c = listener("c", "a");
        assert!(c.accept_transfer("a", "b".into(), 1));
        assert!(c.accept_transfer("b", "a".into(), 2));
        // "a" is host again, and its first transfer arrives a second time
        assert!(!c.accept_transfer("a", "b".into(), 1));
        assert_eq!(c.host_peer_id, "a");
    }

    #[test]
    fn a_missed_transfer_is_made_up_for() {
        // a -> b -> a without c noticing, then a -> d
        let mut a = RoomState::new_as_host("ABCDEFGH".into(), "a".into(), "a".into());
        a.add_participant(person("b"));
        a.add_participant(person("d"));
        a.begin_transfer("b");
        a.accept_transfer("b", "a".into(), 2);
        let mut c = listener("c", "a");
        c.catch_up("b", 7); // not our host
        assert_eq!(c.term, 0);
        c.catch_up("a", a.term);
        assert_eq!((c.host_peer_id.as_str(), c.term), ("a", 2));
        a.begin_transfer("d");
        assert_eq!(a.transfers_made(), [(1, "b".into()), (3, "d".into())]);
        assert!(c.accept_transfer("a", "d".into(), 3));
    }

    #[test]
    fn numbered_transfer_after_one_from_1_2_0() {
        let mut c = listener("c", "a");
        assert!(!c.accept_transfer("b", "d".into(), 2));
        assert!(c.accept_transfer("a", "b".into(), 0));
        assert_eq!((c.host_peer_id.as_str(), c.term), ("d", 2));
    }

    #[test]
    fn names_are_cleaned() {
        for name in ["", "  ", "?", " ? "] {
            assert_eq!(clean_name(name), "Listener");
        }
        assert_eq!(clean_name(" Ada "), "Ada");
        assert_eq!(clean_name(&"x".repeat(500)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn only_the_host_can_begin_a_transfer() {
        let mut b = listener("b", "a");
        assert_eq!(b.begin_transfer("c"), None);
        b.accept_transfer("a", "b".into(), 1);
        assert_eq!(b.begin_transfer("nobody"), None);
        assert_eq!(b.begin_transfer("b"), None);
        assert_eq!(b.begin_transfer("c"), Some(2));
        assert!(!b.is_host());
    }

    /// The TLA+ model on real code: any delivery order, with duplicates and
    /// forged messages mixed in, ends with the same host.
    #[test]
    fn transfers_converge_in_any_order() {
        for seed in 0..5_000 {
            let mut rng = StdRng::seed_from_u64(seed);
            let peers = ["a", "b", "c", "d"];
            let mut host = "a";
            let mut messages = Vec::new();
            for term in 1..=rng.random_range(1..=6u64) {
                let next = loop {
                    let p = peers[rng.random_range(0..peers.len())];
                    if p != host {
                        break p;
                    }
                };
                messages.push((host, next, term));
                host = next;
            }
            let real = messages.len();
            for _ in 0..4 {
                messages.push(messages[rng.random_range(0..real)]);
                messages.push(("m", "m", rng.random_range(1..=6)));
            }
            messages.shuffle(&mut rng);

            let mut e = listener("e", "a");
            for (from, to, term) in messages {
                e.accept_transfer(from, to.into(), term);
                assert_ne!(e.host_peer_id, "m", "seed {seed}");
            }
            assert_eq!(e.host_peer_id, host, "seed {seed}");
            // Nothing but forgeries is left over
            assert!(e.pending_transfers.keys().all(|(from, _)| from == "m"));
        }
    }

    #[test]
    fn seq_filter_drops_old_and_repeated() {
        let mut f = SeqFilter::default();
        assert!(f.accept("a", Some(5)));
        assert!(!f.accept("a", Some(5)));
        assert!(!f.accept("a", Some(4)));
        assert!(f.accept("b", Some(1)));
        assert!(f.accept("a", Some(6)));
        assert!(f.accept("a", None));
    }

    #[test]
    fn prune_keeps_ourselves() {
        let mut a = RoomState::new_as_host("ABCDEFGH".into(), "a".into(), "a".into());
        a.add_participant(person("b"));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(a.prune_silent(Duration::from_millis(1)), ["b"]);
        assert_eq!(a.participants.len(), 1);
    }

    #[test]
    fn claimed_host_flag_is_ignored() {
        let mut a = RoomState::new_as_host("ABCDEFGH".into(), "a".into(), "a".into());
        a.add_participant(Participant {
            is_host: true,
            ..person("m")
        });
        assert!(!a.participants["m"].is_host);
    }

    #[test]
    fn messages_from_1_2_0_still_parse() {
        use crate::sync::SyncMessage;
        let m = r#"{"TransferHost":{"new_host_peer_id":"b"}}"#;
        assert!(matches!(
            serde_json::from_str(m).unwrap(),
            SyncMessage::TransferHost { term: 0, .. }
        ));
    }
}
