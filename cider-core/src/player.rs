//! The local Cider, whichever API version it speaks
//!
//! Cider 4 answers "what is playing, where, and is it running" in one request
//! (API v2). Older versions, and tokens without the needed scopes, go through
//! v1, which needs two.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cider_api::{v2, CiderClient, CiderError, NowPlaying, QueueItem};

use crate::sync::TrackInfo;

/// Most tracks of the queue that are shared
pub const MAX_QUEUE: usize = 100;

const ARTWORK_SIZE: u32 = 600;

/// What Cider is doing right now
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// Loaded track. `song_id` is one that other accounts can play too, or a
    /// library ID (`i.…`) if there is none.
    pub track: Option<TrackInfo>,
    pub is_playing: bool,
    pub position_ms: u64,
}

impl Status {
    pub fn song_id(&self) -> Option<&str> {
        self.track.as_ref().map(|t| t.song_id.as_str())
    }
}

/// Whether other accounts can play this ID
pub fn is_shareable(song_id: &str) -> bool {
    !song_id.is_empty() && !song_id.starts_with("i.")
}

#[derive(Debug, Clone)]
pub struct Player {
    client: CiderClient,
    /// Set once v2 turned out to be unavailable
    v1_only: Arc<AtomicBool>,
}

impl Player {
    pub fn new(client: CiderClient) -> Self {
        Self {
            client,
            v1_only: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn client(&self) -> &CiderClient {
        &self.client
    }

    /// Whether to try v2
    fn v2(&self) -> Option<v2::V2<'_>> {
        (!self.v1_only.load(Ordering::Relaxed)).then(|| self.client.v2())
    }

    /// Whether the error means "use v1 instead"
    fn no_v2(&self, e: &CiderError) -> bool {
        match e {
            CiderError::Unsupported => {
                self.v1_only.store(true, Ordering::Relaxed);
                true
            }
            // Only this area of v2 is off limits, others may work
            e => e.code() == Some("INSUFFICIENT_SCOPE"),
        }
    }

    pub async fn status(&self) -> Result<Status, CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().snapshot().await {
                Ok(s)
                    if s.now_playing
                        .as_ref()
                        .is_none_or(|n| n.play_params.is_some()) =>
                {
                    return Ok(Status {
                        is_playing: s.state == v2::PlaybackState::Playing,
                        position_ms: secs_to_ms(s.time.current_time),
                        track: s.now_playing.as_ref().map(track_info),
                    });
                }
                Ok(_) => {} // no ID to identify the track by
                Err(e) if self.no_v2(&e) => {}
                Err(e) => return Err(e),
            }
        }
        let (track, playing) = tokio::join!(self.client.now_playing(), self.client.is_playing());
        let track = track?;
        Ok(Status {
            is_playing: playing?,
            position_ms: track.as_ref().map_or(0, NowPlaying::current_position_ms),
            track: track.as_ref().map(track_info),
        })
    }

    /// Upcoming tracks, without the current one
    pub async fn upcoming(&self) -> Result<Vec<TrackInfo>, CiderError> {
        if let Some(v2) = self.v2() {
            let page = async {
                let at = v2.queue().position().await?.position;
                v2.queue().list(at + 1, MAX_QUEUE as u32).await
            };
            match page.await {
                Ok(p) => {
                    return Ok(p
                        .items
                        .iter()
                        .filter_map(|e| queue_track(&e.track))
                        .collect())
                }
                Err(e) if self.no_v2(&e) => {}
                Err(e) => return Err(e),
            }
        }
        let items = self.client.get_queue().await?;
        let start = items
            .iter()
            .position(QueueItem::is_current)
            .map_or(0, |i| i + 1);
        Ok(items[start..]
            .iter()
            .filter_map(queue_track)
            .take(MAX_QUEUE)
            .collect())
    }

    pub async fn play_song(&self, id: &str) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().play_item("songs", id).await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.play_item("songs", id).await
    }

    pub async fn play(&self) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().play().await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.play().await
    }

    pub async fn pause(&self) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().pause().await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.pause().await
    }

    pub async fn seek_ms(&self, ms: u64) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().seek(ms as f64 / 1000.0).await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.seek_ms(ms).await
    }

    pub async fn next(&self) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().next().await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.next().await
    }

    pub async fn previous(&self) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.playback().previous(false).await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.previous().await
    }

    pub async fn add_to_queue(&self, song_id: &str) -> Result<(), CiderError> {
        if let Some(v2) = self.v2() {
            match v2.queue().add_later("songs", song_id).await {
                Err(e) if self.no_v2(&e) => {}
                done => return done,
            }
        }
        self.client.play_later("songs", song_id).await
    }
}

fn secs_to_ms(secs: f64) -> u64 {
    (secs.max(0.0) * 1000.0).round() as u64
}

fn track_info(np: &NowPlaying) -> TrackInfo {
    TrackInfo {
        song_id: np
            .play_params
            .as_ref()
            .map(|p| p.shareable_id().unwrap_or(&p.id).to_string())
            .unwrap_or_default(),
        name: np.name.clone(),
        artist: np.artist_name.clone(),
        album: np.album_name.clone(),
        artwork_url: np.artwork_url(ARTWORK_SIZE),
        duration_ms: np.duration_in_millis,
    }
}

fn queue_track(item: &QueueItem) -> Option<TrackInfo> {
    let attrs = item.attributes.as_ref()?;
    let song_id = match &attrs.play_params {
        Some(p) => p.shareable_id().unwrap_or(&p.id).to_string(),
        None => item.id.clone()?,
    };
    Some(TrackInfo {
        song_id,
        name: attrs.name.clone(),
        artist: attrs.artist_name.clone(),
        album: attrs.album_name.clone(),
        artwork_url: attrs
            .artwork
            .as_ref()
            .map(|a| a.url_for_size(ARTWORK_SIZE))
            .unwrap_or_default(),
        duration_ms: attrs.duration_in_millis,
    })
}
