//! Who is connected and which rooms are open, for the logs and Grafana.
//!
//! The apps tell every peer which room they are in. The relay counts them, but
//! never stores or logs room codes, names, songs or IP addresses.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::time::{Duration, Instant};

const ROOM_PREFIX: &str = "cider-room-";
/// Keeps made up versions from filling the database
const MAX_CLIENTS: usize = 40;

#[derive(Default)]
pub struct Stats {
    /// Apps connected right now: when they came and what they run
    people: HashMap<String, (Instant, String)>,
    rooms: HashMap<String, Room>,
    /// The room each app is in
    room_of: HashMap<String, String>,
    circuits: usize,
    last_update: Option<Instant>,

    next_room: u64,
    listening: Duration,
    alone: Duration,
    room_time: Duration,
    people_total: BTreeMap<String, u64>,
    rooms_total: u64,
    rooms_closed: BTreeMap<&'static str, u64>,
    reservations_total: u64,
    circuits_total: u64,
    denied_total: BTreeMap<(&'static str, String), u64>,
    rejected_total: BTreeMap<&'static str, u64>,
}

struct Room {
    /// Used in the logs instead of the room code
    number: u64,
    people: HashSet<String>,
    peak: usize,
    opened: Instant,
}

impl Stats {
    /// Add up the time since the last change
    fn advance(&mut self, now: Instant) {
        let passed = self
            .last_update
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.last_update = Some(now);
        for room in self.rooms.values() {
            if room.people.len() > 1 {
                self.listening += passed * room.people.len() as u32;
                self.room_time += passed;
            } else {
                self.alone += passed;
            }
        }
    }

    /// An app connected
    pub fn connected(&mut self, peer: &str, agent: &str, now: Instant) -> String {
        let mut client = client(agent);
        if !self.people_total.contains_key(&client) && self.people_total.len() >= MAX_CLIENTS {
            client = labels("other", "other");
        }
        if self
            .people
            .insert(peer.to_string(), (now, client.clone()))
            .is_none()
        {
            *self.people_total.entry(client.clone()).or_default() += 1;
        }
        let version = client.replace("version=", "").replace("platform=", "").replace('"', "");
        format!(
            "app connected: {} ({}), {} now",
            short(peer),
            version.replace(',', ", "),
            self.people.len()
        )
    }

    /// Everything about this peer is gone. Returns lines for the log.
    pub fn disconnected(&mut self, peer: &str, now: Instant) -> Vec<String> {
        let mut lines = self.left_room(peer, now);
        if let Some((since, _)) = self.people.remove(peer) {
            lines.push(format!(
                "app disconnected: {} after {}, {} now",
                short(peer),
                human(now - since),
                self.people.len()
            ));
        }
        lines
    }

    pub fn joined_room(&mut self, peer: &str, topic: &str, now: Instant) -> Vec<String> {
        if !topic.starts_with(ROOM_PREFIX) || self.room_of.get(peer).is_some_and(|r| r == topic) {
            return Vec::new();
        }
        let mut lines = self.left_room(peer, now); // an app is in one room at a time
        self.advance(now);
        self.room_of.insert(peer.to_string(), topic.to_string());
        if !self.rooms.contains_key(topic) {
            self.next_room += 1;
            self.rooms_total += 1;
        }
        let number = self.next_room;
        let room = self.rooms.entry(topic.to_string()).or_insert_with(|| Room {
            number,
            people: HashSet::new(),
            peak: 0,
            opened: now,
        });
        room.people.insert(peer.to_string());
        room.peak = room.peak.max(room.people.len());
        lines.push(format!(
            "room #{}: {} joined, {} in the room",
            room.number,
            short(peer),
            room.people.len()
        ));
        lines
    }

    pub fn left_room(&mut self, peer: &str, now: Instant) -> Vec<String> {
        self.advance(now);
        let Some(topic) = self.room_of.remove(peer) else {
            return Vec::new();
        };
        let Some(room) = self.rooms.get_mut(&topic) else {
            return Vec::new();
        };
        room.people.remove(peer);
        let mut lines = vec![format!(
            "room #{}: {} left, {} in the room",
            room.number,
            short(peer),
            room.people.len()
        )];
        if room.people.is_empty() {
            lines.push(format!(
                "room #{}: closed after {}, at most {} people",
                room.number,
                human(now - room.opened),
                room.peak
            ));
            let size = match room.peak {
                1 => "1",
                2 => "2",
                3 => "3",
                4 => "4",
                _ => "5+",
            };
            *self.rooms_closed.entry(size).or_default() += 1;
            self.rooms.remove(&topic);
        }
        lines
    }

    pub fn reservation(&mut self) {
        self.reservations_total += 1;
    }

    pub fn circuit_opened(&mut self) {
        self.circuits += 1;
        self.circuits_total += 1;
    }

    pub fn circuit_closed(&mut self) {
        self.circuits = self.circuits.saturating_sub(1);
    }

    pub fn denied(&mut self, what: &'static str, why: String) {
        *self.denied_total.entry((what, why)).or_default() += 1;
    }

    /// Something that isn't the app connected (mostly internet scanners)
    pub fn rejected(&mut self, why: &'static str) {
        *self.rejected_total.entry(why).or_default() += 1;
    }

    pub fn summary(&self) -> String {
        format!(
            "{} apps connected, {} rooms open, {} people listening together, {} relayed connections",
            self.people.len(),
            self.rooms.len(),
            self.together(),
            self.circuits
        )
    }

    fn together(&self) -> usize {
        let sizes = self.rooms.values().map(|r| r.people.len());
        sizes.filter(|n| *n > 1).sum()
    }

    /// Prometheus text format
    pub fn render(&mut self, now: Instant) -> String {
        self.advance(now);
        let mut out = String::new();
        let shared = self.rooms.values().filter(|r| r.people.len() > 1).count();
        let largest = self.rooms.values().map(|r| r.people.len()).max();

        let mut clients: BTreeMap<&str, usize> = BTreeMap::new();
        for client in self.people_total.keys() {
            clients.insert(client, 0);
        }
        for (_, client) in self.people.values() {
            *clients.entry(client).or_default() += 1;
        }
        let apps = clients.iter().map(|(c, n)| (c.to_string(), *n as f64));
        metric(
            &mut out,
            "apps_connected",
            "gauge",
            "Apps connected now",
            apps,
        );
        let people = [
            ("state=\"together\"".into(), self.together() as f64),
            ("state=\"alone\"".into(), (self.rooms.len() - shared) as f64),
        ];
        metric(&mut out, "people", "gauge", "People in a room now", people);
        let rooms = [
            ("state=\"together\"".into(), shared as f64),
            ("state=\"alone\"".into(), (self.rooms.len() - shared) as f64),
        ];
        metric(
            &mut out,
            "rooms",
            "gauge",
            "Open rooms, with company or with one person",
            rooms,
        );
        one(
            &mut out,
            "largest_room",
            "gauge",
            "People in the largest room now",
            largest.unwrap_or(0) as f64,
        );
        one(
            &mut out,
            "circuits",
            "gauge",
            "Relayed connections now",
            self.circuits as f64,
        );

        let total = self
            .people_total
            .iter()
            .map(|(c, n)| (c.clone(), *n as f64));
        metric(
            &mut out,
            "apps_total",
            "counter",
            "Apps that connected",
            total,
        );
        one(
            &mut out,
            "rooms_total",
            "counter",
            "Rooms opened",
            self.rooms_total as f64,
        );
        let closed = ["1", "2", "3", "4", "5+"].map(|size| {
            let n = self.rooms_closed.get(size).copied().unwrap_or(0);
            (format!("people=\"{size}\""), n as f64)
        });
        metric(
            &mut out,
            "rooms_closed_total",
            "counter",
            "Closed rooms by most people at once",
            closed,
        );
        let time = [
            ("state=\"together\"".into(), self.listening.as_secs_f64()),
            ("state=\"alone\"".into(), self.alone.as_secs_f64()),
        ];
        metric(
            &mut out,
            "people_seconds_total",
            "counter",
            "Time spent in rooms, added up over people",
            time,
        );
        one(
            &mut out,
            "room_seconds_total",
            "counter",
            "Time rooms had at least two people",
            self.room_time.as_secs_f64(),
        );
        one(
            &mut out,
            "reservations_total",
            "counter",
            "Accepted relay reservations",
            self.reservations_total as f64,
        );
        one(
            &mut out,
            "circuits_total",
            "counter",
            "Relayed connections",
            self.circuits_total as f64,
        );
        let denied = self
            .denied_total
            .iter()
            .map(|((what, why), n)| (format!("what=\"{what}\",reason=\"{why}\""), *n as f64));
        metric(
            &mut out,
            "denied_total",
            "counter",
            "Requests over a limit",
            denied,
        );
        let rejected = self
            .rejected_total
            .iter()
            .map(|(why, n)| (format!("reason=\"{why}\""), *n as f64));
        metric(
            &mut out,
            "rejected_total",
            "counter",
            "Connections that were not the app",
            rejected,
        );
        out
    }
}

fn metric(
    out: &mut String,
    name: &str,
    kind: &str,
    help: &str,
    values: impl IntoIterator<Item = (String, f64)>,
) {
    let _ = writeln!(
        out,
        "# HELP cider_relay_{name} {help}\n# TYPE cider_relay_{name} {kind}"
    );
    for (labels, value) in values {
        let _ = writeln!(out, "cider_relay_{name}{{{labels}}} {value}");
    }
}

fn one(out: &mut String, name: &str, kind: &str, help: &str, value: f64) {
    metric(out, name, kind, help, [(String::new(), value)]);
}

fn labels(version: &str, platform: &str) -> String {
    format!("version=\"{version}\",platform=\"{platform}\"")
}

/// "cider-together/1.4.0 (linux)", sent since 1.4.0
fn client(agent: &str) -> String {
    let parsed = agent.strip_prefix("cider-together/").and_then(|rest| {
        let (version, platform) = rest.strip_suffix(')')?.split_once(" (")?;
        let valid = version.len() <= 12
            && !version.is_empty()
            && version.chars().all(|c| c.is_ascii_digit() || c == '.')
            && ["macos", "windows", "linux"].contains(&platform);
        valid.then(|| labels(version, platform))
    });
    parsed.unwrap_or_else(|| labels("before 1.4.0", "unknown"))
}

pub fn short(peer: &str) -> &str {
    // All IDs start the same, the end tells them apart
    peer.get(peer.len().saturating_sub(6)..).unwrap_or(peer)
}

fn human(time: Duration) -> String {
    let seconds = time.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(stats: &mut Stats, now: Instant, name: &str) -> f64 {
        let text = stats.render(now);
        let line = text
            .lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("{name} missing in {text}"));
        line.rsplit(' ').next().unwrap().parse().unwrap()
    }
    const TOGETHER: &str = "cider_relay_people{state=\"together\"}";
    const TIME: &str = "cider_relay_people_seconds_total{state=\"together\"}";

    #[test]
    fn counts_people_rooms_and_time() {
        let mut s = Stats::default();
        let t = Instant::now();
        let at = |secs| t + Duration::from_secs(secs);
        for p in ["peer-a", "peer-b", "peer-c"] {
            s.connected(p, "cider-together/1.4.0 (linux)", t);
        }
        s.joined_room("peer-a", "cider-room-ABCD", at(0));
        assert_eq!(value(&mut s, at(10), TOGETHER), 0.0);
        s.joined_room("peer-b", "cider-room-ABCD", at(10));
        s.joined_room("peer-b", "cider-room-ABCD", at(15)); // repeated
        assert_eq!(value(&mut s, at(20), TOGETHER), 2.0);
        assert_eq!(value(&mut s, at(20), TIME), 20.0);
        s.joined_room("peer-c", "cider-room-ABCD", at(20));
        s.left_room("peer-a", at(30)); // 3 people for 10 s
        assert_eq!(value(&mut s, at(30), TIME), 50.0);
        s.disconnected("peer-a", at(30));
        s.disconnected("peer-b", at(30));
        let lines = s.disconnected("peer-c", at(40));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("closed after 40s, at most 3 people")),
            "{lines:?}"
        );
        assert!(
            lines.iter().all(|l| !l.contains("ABCD")),
            "room code in {lines:?}"
        );
        assert_eq!(value(&mut s, at(90), TIME), 50.0);
        assert_eq!(
            value(
                &mut s,
                at(90),
                "cider_relay_rooms_closed_total{people=\"3\"}"
            ),
            1.0
        );
        assert!(!s.render(at(90)).contains("ABCD"));
        assert!(s.rooms.is_empty() && s.room_of.is_empty() && s.people.is_empty());
    }

    #[test]
    fn switching_rooms_leaves_the_old_one() {
        let mut s = Stats::default();
        let t = Instant::now();
        s.joined_room("peer-a", "cider-room-ONE", t);
        s.joined_room("peer-a", "cider-room-TWO", t);
        s.joined_room("peer-a", "something-else", t);
        assert_eq!(s.rooms.len(), 1);
        assert_eq!(value(&mut s, t, "cider_relay_rooms_total"), 2.0);
    }

    #[test]
    fn unknown_clients_cannot_inject_labels() {
        assert_eq!(
            client("cider-together/1.4.0 (macos)"),
            labels("1.4.0", "macos")
        );
        for bad in [
            "rust-libp2p/0.47.0",
            "cider-together/1\"} 5 (linux)",
            "cider-together/1.4.0 (bsd)",
            "",
        ] {
            assert_eq!(client(bad), labels("before 1.4.0", "unknown"));
        }
    }
}
