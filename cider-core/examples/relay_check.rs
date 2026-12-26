//! Checks that two apps can reach each other through the real relay.
//!
//! cargo run -p cider-core --example relay_check -- [seconds] [relay address]
use cider_core::network::{NetworkConfig, NetworkEvent, NetworkManager};
use cider_core::sync::SyncMessage;
use std::time::{Duration, Instant};

// RUST_LOG shows the details, ROOM puts several checks in one room
#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let seconds = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let config = NetworkConfig {
        enable_mdns: false,
        loopback_only: true,
        bootstrap_nodes: std::env::args().skip(2).collect(),
        ..Default::default()
    };
    let code = &std::env::var("ROOM").unwrap_or(format!("TEST{}", std::process::id()));
    let (host, mut host_events) = NetworkManager::with_config(config.clone())
        .unwrap()
        .start()
        .unwrap();
    let (guest, mut guest_events) = NetworkManager::with_config(config)
        .unwrap()
        .start()
        .unwrap();
    host.create_room(code).unwrap();
    guest.join_room(code).unwrap();

    let start = Instant::now();
    let mut host_addresses: Vec<String> = Vec::new();
    let (mut sent, mut received, mut last) = (0u32, 0u32, None::<Instant>);
    let mut longest_gap = Duration::ZERO;
    let mut redial = tokio::time::interval(Duration::from_secs(2));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    while start.elapsed() < Duration::from_secs(seconds) {
        tokio::select! {
            _ = redial.tick() => {
                // Like the app, which asks for the addresses every 5 seconds
                if last.is_none() {
                    for address in &host_addresses {
                        guest.dial_peer(address).unwrap();
                    }
                }
            }
            _ = tick.tick() => {
                if last.is_some() { sent += 1; }
                let _ = host.broadcast(code, SyncMessage::Ping { sent_at_ms: start.elapsed().as_millis() as u64 });
            }
            Some(event) = host_events.recv() => if let NetworkEvent::ListeningAddresses { addresses } = event {
                if host_addresses.is_empty() {
                    println!("{:?} host reachable through the relay", start.elapsed());
                }
                host_addresses = addresses;
            },
            Some(event) = guest_events.recv() => match event {
                NetworkEvent::Message { .. } => {
                    match last { None => println!("{:?} first message arrived", start.elapsed()),
                        Some(l) => longest_gap = longest_gap.max(l.elapsed()) }
                    last = Some(Instant::now());
                    received += 1;
                }
                NetworkEvent::PeerSubscribed { .. } => println!("{:?} guest sees host", start.elapsed()),
                NetworkEvent::PeerUnsubscribed { .. } => println!("{:?} guest lost host", start.elapsed()),
                _ => {}
            },
        }
    }
    println!("sent {sent}, received {received}, longest gap {longest_gap:?}");
    std::process::exit(if received > 0 { 0 } else { 1 });
}
