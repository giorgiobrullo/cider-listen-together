//! Makes the local Cider follow the host
//!
//! Incoming messages only update a target ("the host plays X, at Y, since Z").
//! One task per room compares the target with Cider and corrects what differs.
//! A slow Cider therefore never delays network messages, and when several
//! updates arrive meanwhile only the newest one counts.

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::clock::HostClock;
use crate::player::{is_shareable, Player, Status};
use crate::seek_calibrator::SharedSeekCalibrator;

/// Drift that is always corrected
const MAX_DRIFT_MS: u64 = 3000;
/// Drift that is corrected if it persists, or after an explicit seek
const SMALL_DRIFT_MS: u64 = 1000;
/// Position difference that matters while paused
const PAUSED_DRIFT_MS: u64 = 500;
/// Least time between corrections of small drift: seeking is audible
const SMALL_DRIFT_COOLDOWN: Duration = Duration::from_secs(10);
/// Corrections of small drift without cooldown, after a new song or a command.
/// Cider needs longer to buffer a new song than to seek in a loaded one.
const QUICK_CORRECTIONS: u32 = 2;
/// Time Cider gets to settle after a seek before its position is trusted
const SETTLE: Duration = Duration::from_millis(1200);
/// How long a song may take to load
const LOAD_TIMEOUT: Duration = Duration::from_secs(8);
const LOAD_POLL: Duration = Duration::from_millis(100);
/// Pause before a song that failed to load is tried again
const RETRY_FAILED: Duration = Duration::from_secs(30);
/// Do not load a song that the host is about to finish
const END_MARGIN_MS: u64 = 2500;

/// What the host is doing
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub song_id: Option<String>,
    pub name: String,
    /// `0` if unknown
    pub duration_ms: u64,
    pub is_playing: bool,
    pub position_ms: u64,
    /// Host's clock when `position_ms` was read
    pub stamped_ms: u64,
    pub received: Option<Instant>,
    /// Counts explicit commands (seek, play, pause, track change), which are
    /// followed more closely than periodic heartbeats
    pub command: u64,
}

/// Measured on every comparison, for the debug view
#[derive(Debug, Clone, Copy)]
pub struct Measurement {
    pub drift_ms: i64,
    pub age_ms: u64,
}

pub struct Follower<M, E> {
    pub player: Arc<RwLock<Player>>,
    pub clock: Arc<Mutex<HostClock>>,
    pub calibrator: SharedSeekCalibrator,
    pub on_measure: M,
    pub on_error: E,
}

#[derive(Default)]
struct Memory {
    /// Song that could not be loaded, and when
    failed: Option<(String, Instant)>,
    /// `(wanted, loaded)`: Apple Music may serve a song under another ID in
    /// the listener's country
    alias: Option<(String, String)>,
    last_seek: Option<Instant>,
    /// Song and time of the seek the calibrator is waiting to measure
    measuring: Option<String>,
    small_drift_seen: bool,
    /// Small corrections since the last new song or command
    corrections: u32,
    done_command: u64,
}

impl<M: Fn(Measurement), E: Fn(String)> Follower<M, E> {
    /// Follow until the task is aborted or the room is gone
    pub async fn run(self, mut target: watch::Receiver<Target>) {
        let mut memory = Memory::default();
        loop {
            if target.borrow_and_update().received.is_some() {
                self.reconcile(&mut memory, &target).await;
            }
            // `changed` returns at once if something arrived meanwhile
            if target.changed().await.is_err() {
                return;
            }
        }
    }

    fn player(&self) -> Player {
        self.player.read().unwrap().clone()
    }

    /// Where the host is now, and how old the message is
    fn host_position(&self, t: &Target) -> (u64, u64) {
        let since = t.received.map(|r| r.elapsed()).unwrap_or_default();
        let age = self.clock.lock().unwrap().age_ms(t.stamped_ms, since);
        let position = if t.is_playing {
            t.position_ms + age
        } else {
            t.position_ms
        };
        (position, age)
    }

    async fn reconcile(&self, m: &mut Memory, target: &watch::Receiver<Target>) {
        let player = self.player();
        let status = match player.status().await {
            Ok(s) => s,
            Err(e) => {
                debug!("Cider not available: {}", e);
                return;
            }
        };

        // Read after waiting for Cider, which can take a while
        let t = &target.borrow().clone();

        // Nothing we could play along to
        let Some(want) = t.song_id.as_deref().filter(|id| is_shareable(id)) else {
            if status.is_playing {
                let _ = player.pause().await;
            }
            return;
        };

        if !m.matches(want, &status) {
            if let Some((id, at)) = &m.failed {
                if id == want && at.elapsed() < RETRY_FAILED {
                    // Silence is better than a different song
                    if status.is_playing {
                        let _ = player.pause().await;
                    }
                    return;
                }
            }
            let (position, _) = self.host_position(t);
            if t.is_playing && t.duration_ms > 0 && position + END_MARGIN_MS > t.duration_ms {
                debug!("Host is about to change tracks, waiting");
                return;
            }
            match self.load(&player, t, want, &status, m, target).await {
                Load::Ready => {}
                Load::Superseded => return,
                Load::Failed(why) => {
                    warn!("Could not play {}: {}", want, why);
                    if m.failed.as_ref().is_none_or(|(id, _)| id != want) {
                        let name = if t.name.is_empty() { want } else { &t.name };
                        (self.on_error)(format!("Could not play \"{name}\" in Cider: {why}"));
                    }
                    m.failed = Some((want.to_string(), Instant::now()));
                    let _ = player.pause().await;
                    return;
                }
            }
            // The host may have paused or moved within the song meanwhile
            let t = &target.borrow().clone();
            if t.song_id.as_deref() != Some(want) {
                return;
            }
            m.failed = None;
            m.done_command = t.command;
            m.corrections = 0;
            // Loading starts playback by itself
            if t.is_playing {
                self.seek_playing(&player, t, want, m).await;
            } else {
                let _ = player.pause().await;
                let _ = player.seek_ms(t.position_ms).await;
            }
            return;
        }
        m.failed = None;

        let is_command = t.command != m.done_command;
        m.done_command = t.command;
        if is_command {
            m.corrections = 0;
        }

        if !t.is_playing {
            if status.is_playing {
                let _ = player.pause().await;
            }
            m.measuring = None;
            // No buffering to compensate for while paused
            if status.position_ms.abs_diff(t.position_ms) > PAUSED_DRIFT_MS {
                let _ = player.seek_ms(t.position_ms).await;
            }
            return;
        }

        if !status.is_playing {
            info!("Host is playing, resuming");
            if player.play().await.is_ok() {
                self.seek_playing(&player, t, want, m).await;
            }
            return;
        }

        if m.last_seek.is_some_and(|at| at.elapsed() < SETTLE) && !is_command {
            return;
        }

        let (expected, age_ms) = self.host_position(t);
        let drift_ms = status.position_ms as i64 - expected as i64;
        let drift = drift_ms.unsigned_abs();
        debug!("Drift {:+}ms (age {}ms)", drift_ms, age_ms);
        (self.on_measure)(Measurement { drift_ms, age_ms });
        // After a command, the drift is what the host did, not our buffering
        if m.measuring.take().as_deref() == Some(want) && !is_command {
            self.calibrator
                .write()
                .unwrap()
                .measure_if_pending(drift_ms);
        }

        let small = drift > SMALL_DRIFT_MS;
        let rested = m
            .last_seek
            .is_none_or(|at| at.elapsed() > SMALL_DRIFT_COOLDOWN);
        let persistent =
            small && m.small_drift_seen && (rested || m.corrections < QUICK_CORRECTIONS);
        m.small_drift_seen = small;
        if drift > MAX_DRIFT_MS || persistent || (small && is_command) {
            info!("Correcting {:+}ms of drift", drift_ms);
            m.corrections += 1;
            self.seek_playing(&player, t, want, m).await;
        }
    }

    /// Seek to where the host will be once Cider has buffered
    async fn seek_playing(&self, player: &Player, t: &Target, want: &str, m: &mut Memory) {
        let position = self.host_position(t).0 + self.calibrator.read().unwrap().offset_ms();
        if t.duration_ms > 0 && position >= t.duration_ms {
            return;
        }
        if player.seek_ms(position).await.is_ok() {
            self.calibrator.write().unwrap().mark_seek_performed();
            m.last_seek = Some(Instant::now());
            m.measuring = Some(want.to_string());
            m.small_drift_seen = false;
        }
    }

    async fn load(
        &self,
        player: &Player,
        t: &Target,
        want: &str,
        before: &Status,
        m: &mut Memory,
        changes: &watch::Receiver<Target>,
    ) -> Load {
        info!("Loading {} (was {:?})", want, before.song_id());
        if let Err(e) = player.play_song(want).await {
            return Load::Failed(e.to_string());
        }
        let start = Instant::now();
        loop {
            tokio::time::sleep(LOAD_POLL).await;
            if changes.borrow().song_id.as_deref() != Some(want) {
                debug!("Host moved on while loading");
                return Load::Superseded;
            }
            let Ok(now) = player.status().await else {
                if start.elapsed() > LOAD_TIMEOUT {
                    return Load::Failed("Cider stopped responding".into());
                }
                continue;
            };
            if m.matches(want, &now) {
                info!("Loaded after {:?}", start.elapsed());
                return Load::Ready;
            }
            // Same song under another ID
            if let (Some(track), true) = (&now.track, now.song_id() != before.song_id()) {
                if !t.name.is_empty() && track.name.to_lowercase() == t.name.to_lowercase() {
                    info!("{} is {} here", want, track.song_id);
                    m.alias = Some((want.to_string(), track.song_id.clone()));
                    return Load::Ready;
                }
            }
            if start.elapsed() > LOAD_TIMEOUT {
                return Load::Failed("it did not start in time".into());
            }
        }
    }
}

enum Load {
    Ready,
    /// The host plays something else by now
    Superseded,
    Failed(String),
}

impl Memory {
    fn matches(&self, want: &str, status: &Status) -> bool {
        let Some(id) = status.song_id() else {
            return false;
        };
        id == want
            || self
                .alias
                .as_ref()
                .is_some_and(|(w, loaded)| w == want && loaded == id)
    }
}
