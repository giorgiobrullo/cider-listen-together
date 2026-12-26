//! Checks that two apps can reach each other through the real relay.
//!
//! cargo run -p cider-core --example relay_check -- [seconds] [relay address]
use cider_core::network::{NetworkConfig, NetworkEvent, NetworkManager};
use cider_core::sync::SyncMessage;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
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
    let code = "TESTRELAY";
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
    let mut dialed = false;
    let (mut sent, mut received, mut last) = (0u32, 0u32, None::<Instant>);
    let mut longest_gap = Duration::ZERO;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    while start.elapsed() < Duration::from_secs(seconds) {
        tokio::select! {
            _ = tick.tick() => {
                if last.is_some() { sent += 1; }
                let _ = host.broadcast(code, SyncMessage::Ping { sent_at_ms: start.elapsed().as_millis() as u64 });
            }
            Some(event) = host_events.recv() => if let NetworkEvent::ListeningAddresses { addresses } = event {
                if !dialed {
                    println!("{:?} host reachable through the relay", start.elapsed());
                    for address in addresses { guest.dial_peer(&address).unwrap(); }
                    dialed = true;
                }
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
