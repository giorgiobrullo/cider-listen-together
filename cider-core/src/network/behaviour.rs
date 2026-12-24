//! libp2p Network Behaviour
//!
//! Implements the P2P networking layer using libp2p with:
//! - mDNS for local network discovery
//! - TCP + QUIC transports for connectivity
//! - Relay client for NAT traversal (internet connectivity)
//! - DCUtR for hole punching (direct connections through NAT)

use futures::StreamExt;
use libp2p::core::transport::ListenerId;
use libp2p::{
    dcutr, gossipsub, identify, identity, kad, mdns, noise, ping, relay,
    swarm::behaviour::toggle::Toggle, swarm::NetworkBehaviour, swarm::SwarmEvent, tcp, yamux,
    Multiaddr, PeerId, StreamProtocol, Swarm,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::sync::SyncMessage;

/// Default IPFS bootstrap nodes with direct TCP/QUIC addresses
/// Using direct IP addresses to avoid DNS resolution issues with /dnsaddr
const DEFAULT_BOOTSTRAP_NODES: &[&str] = &[
    // mars.i.ipfs.io
    "/ip4/104.131.131.82/tcp/4001/p2p/QmaCpDMGvV2BGHeYERUEnRQAwe3N8SzbUtfsmvsqQLuvuJ",
    "/ip4/104.131.131.82/udp/4001/quic-v1/p2p/QmaCpDMGvV2BGHeYERUEnRQAwe3N8SzbUtfsmvsqQLuvuJ",
    // saturn.i.ipfs.io
    "/ip4/178.128.122.218/tcp/4001/p2p/QmbLHAnMoJPWSCR5Zhtx6BHJX9KiKNN6tpvbUcqanj75Nb",
    "/ip4/178.128.122.218/udp/4001/quic-v1/p2p/QmbLHAnMoJPWSCR5Zhtx6BHJX9KiKNN6tpvbUcqanj75Nb",
    // pluto.i.ipfs.io
    "/ip4/139.178.68.217/tcp/4001/p2p/QmNnooDu7bfjPFoTZYxMNLWUQJyrVwtbZg5gBMjTezGAJN",
    "/ip4/139.178.68.217/udp/4001/quic-v1/p2p/QmNnooDu7bfjPFoTZYxMNLWUQJyrVwtbZg5gBMjTezGAJN",
    // neptune.i.ipfs.io
    "/ip4/128.199.219.111/tcp/4001/p2p/QmQCU2EcMqAqQPR2i9bChDtGNJchTbq5TbXJJ16u19uLTa",
    "/ip4/128.199.219.111/udp/4001/quic-v1/p2p/QmQCU2EcMqAqQPR2i9bChDtGNJchTbq5TbXJJ16u19uLTa",
];

/// How often to check on the relay and the signaling entry
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);

/// Joiners only look at the last 5 minutes of signaling messages, so the
/// room has to be announced again before that
const REANNOUNCE_INTERVAL: Duration = Duration::from_secs(240);

/// Default signaling server URL (ntfy.sh)
const DEFAULT_SIGNALING_URL: &str = "https://ntfy.sh";

/// Network configuration
#[derive(Debug, Clone)]
pub struct NetworkConfig {
    /// Bootstrap nodes for DHT discovery
    /// If empty, uses DEFAULT_BOOTSTRAP_NODES
    pub bootstrap_nodes: Vec<String>,
    /// Signaling server URL (e.g., "https://ntfy.sh" or your own)
    pub signaling_url: String,
    /// Whether to enable mDNS for local network discovery
    pub enable_mdns: bool,
    /// Whether to enable DHT for internet discovery
    pub enable_dht: bool,
    /// Only listen on 127.0.0.1 (for tests)
    pub loopback_only: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            bootstrap_nodes: Vec::new(), // Use defaults
            signaling_url: DEFAULT_SIGNALING_URL.to_string(),
            enable_mdns: true,
            enable_dht: true,
            loopback_only: false,
        }
    }
}

impl NetworkConfig {
    /// Get the effective bootstrap nodes (custom or defaults)
    pub fn get_bootstrap_nodes(&self) -> Vec<&str> {
        if self.bootstrap_nodes.is_empty() {
            DEFAULT_BOOTSTRAP_NODES.to_vec()
        } else {
            self.bootstrap_nodes.iter().map(|s| s.as_str()).collect()
        }
    }
}

/// Network-related errors
#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("Failed to create transport: {0}")]
    Transport(String),

    #[error("Failed to connect to peer: {0}")]
    Connection(String),

    #[error("Room not found: {0}")]
    RoomNotFound(String),

    #[error("Already in a room")]
    AlreadyInRoom,

    #[error("Not in a room")]
    NotInRoom,

    #[error("libp2p error: {0}")]
    Libp2p(String),

    #[error("Join timeout")]
    JoinTimeout,
}

/// Combined network behaviour with mDNS + Relay + DHT for internet connectivity
#[derive(NetworkBehaviour)]
pub struct CiderBehaviour {
    /// Ping for connection keep-alive
    ping: ping::Behaviour,
    /// Relay client for NAT traversal
    relay_client: relay::client::Behaviour,
    /// DCUtR for hole punching (direct connections through relay)
    dcutr: dcutr::Behaviour,
    /// mDNS for local network discovery
    mdns: Toggle<mdns::tokio::Behaviour>,
    /// Peer identification
    identify: identify::Behaviour,
    /// Pub/sub for room messages
    gossipsub: gossipsub::Behaviour,
    /// Kademlia DHT for peer discovery over internet
    kademlia: kad::Behaviour<kad::store::MemoryStore>,
}

/// Events emitted by the network manager
#[derive(Debug, Clone)]
pub enum NetworkEvent {
    /// Network is ready (listening)
    Ready { peer_id: String },
    /// Received a sync message from a peer
    Message {
        room_code: String,
        /// Peer that wrote and signed the message, not the one that forwarded it
        from: String,
        /// Signed sequence number, strictly increasing per author
        seq: Option<u64>,
        message: SyncMessage,
    },
    /// A peer subscribed to our room topic
    PeerSubscribed { room_code: String, peer_id: String },
    /// A peer unsubscribed from our room topic
    PeerUnsubscribed { room_code: String, peer_id: String },
    /// Current listening addresses (sent after room creation/join)
    ListeningAddresses { addresses: Vec<String> },
    /// Bootstrap/connectivity status update
    BootstrapStatus {
        /// Number of bootstrap nodes we're connected to
        connected_bootstrap_nodes: usize,
        /// Total bootstrap nodes configured
        total_bootstrap_nodes: usize,
        /// Number of active relay connections
        relay_connections: usize,
        /// Whether DHT bootstrap completed
        dht_ready: bool,
    },
    /// Error occurred
    Error(String),
}

/// Commands sent to the network manager
#[derive(Debug)]
pub enum NetworkCommand {
    /// Create a room with the given code
    CreateRoom { room_code: String },
    /// Join a room with the given code
    JoinRoom { room_code: String },
    /// Leave the current room
    LeaveRoom,
    /// Broadcast a message to the room, if we are still in it
    Broadcast {
        room_code: String,
        message: SyncMessage,
    },
    /// Dial a peer directly by multiaddr (for manual connection)
    DialPeer { multiaddr: String },
    /// Shutdown the network
    Shutdown,
}

/// Handle to communicate with the running network
#[derive(Clone)]
pub struct NetworkHandle {
    command_tx: mpsc::UnboundedSender<NetworkCommand>,
    pub local_peer_id: String,
    listening: Arc<RwLock<Vec<String>>>,
}

impl NetworkHandle {
    /// Addresses we currently listen on
    pub fn listening_addresses(&self) -> Vec<String> {
        self.listening.read().unwrap().clone()
    }

    pub fn create_room(&self, room_code: &str) -> Result<(), NetworkError> {
        self.command_tx
            .send(NetworkCommand::CreateRoom {
                room_code: room_code.to_string(),
            })
            .map_err(|_| NetworkError::Libp2p("Network task closed".to_string()))
    }

    pub fn join_room(&self, room_code: &str) -> Result<(), NetworkError> {
        self.command_tx
            .send(NetworkCommand::JoinRoom {
                room_code: room_code.to_string(),
            })
            .map_err(|_| NetworkError::Libp2p("Network task closed".to_string()))
    }

    pub fn leave_room(&self) -> Result<(), NetworkError> {
        self.command_tx
            .send(NetworkCommand::LeaveRoom)
            .map_err(|_| NetworkError::Libp2p("Network task closed".to_string()))
    }

    pub fn broadcast(&self, room_code: &str, message: SyncMessage) -> Result<(), NetworkError> {
        self.command_tx
            .send(NetworkCommand::Broadcast {
                room_code: room_code.to_string(),
                message,
            })
            .map_err(|_| NetworkError::Libp2p("Network task closed".to_string()))
    }

    pub fn shutdown(&self) {
        let _ = self.command_tx.send(NetworkCommand::Shutdown);
    }

    pub fn dial_peer(&self, multiaddr: &str) -> Result<(), NetworkError> {
        self.command_tx
            .send(NetworkCommand::DialPeer {
                multiaddr: multiaddr.to_string(),
            })
            .map_err(|_| NetworkError::Libp2p("Network task closed".to_string()))
    }
}

/// Manages P2P networking - runs in a background task
pub struct NetworkManager {
    /// Our local peer ID
    local_peer_id: PeerId,
    /// Our keypair
    keypair: identity::Keypair,
    /// Network configuration
    config: NetworkConfig,
    /// Discovered peers (via mDNS or relay)
    discovered_peers: HashSet<PeerId>,
    /// Current room topic (if in a room)
    room_topic: Option<gossipsub::IdentTopic>,
    /// Current room code (for DHT cleanup)
    room_code: Option<String>,
    /// Peers subscribed to our room topic
    room_peers: HashSet<PeerId>,
    /// Connected relay servers
    connected_relays: HashSet<PeerId>,
    /// Peers we are connected to that can relay for us, and their addresses
    relays: HashMap<PeerId, Vec<Multiaddr>>,
    /// Requested or active reservations
    relay_listeners: HashMap<ListenerId, PeerId>,
    /// Our listening addresses (for signaling)
    listening: Arc<RwLock<Vec<String>>>,
    /// When we last announced our addresses for signaling
    last_announce: Instant,
    /// Connected bootstrap node peer IDs
    connected_bootstrap_peers: HashSet<PeerId>,
    /// Expected bootstrap peer IDs (extracted from config)
    expected_bootstrap_peers: HashSet<PeerId>,
    /// Whether DHT bootstrap has completed
    dht_bootstrapped: bool,
}

impl NetworkManager {
    /// Create a new network manager with default config
    pub fn new() -> Result<Self, NetworkError> {
        Self::with_config(NetworkConfig::default())
    }

    /// Create a new network manager with custom config
    pub fn with_config(config: NetworkConfig) -> Result<Self, NetworkError> {
        let keypair = identity::Keypair::generate_ed25519();
        let local_peer_id = PeerId::from(keypair.public());

        info!("Local peer ID: {}", local_peer_id);

        // Extract expected bootstrap peer IDs from config
        let mut expected_bootstrap_peers = HashSet::new();
        for addr_str in config.get_bootstrap_nodes() {
            if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                if let Some(peer_id) = addr.iter().find_map(|p| {
                    if let libp2p::multiaddr::Protocol::P2p(id) = p {
                        Some(id)
                    } else {
                        None
                    }
                }) {
                    expected_bootstrap_peers.insert(peer_id);
                }
            }
        }
        info!(
            "Network config: {} bootstrap nodes, signaling: {}",
            expected_bootstrap_peers.len(),
            config.signaling_url
        );

        Ok(Self {
            local_peer_id,
            keypair,
            config,
            discovered_peers: HashSet::new(),
            room_topic: None,
            room_code: None,
            room_peers: HashSet::new(),
            connected_relays: HashSet::new(),
            relays: HashMap::new(),
            relay_listeners: HashMap::new(),
            listening: Arc::default(),
            last_announce: Instant::now(),
            connected_bootstrap_peers: HashSet::new(),
            expected_bootstrap_peers,
            dht_bootstrapped: false,
        })
    }

    /// Get the signaling server URL
    pub fn signaling_url(&self) -> &str {
        &self.config.signaling_url
    }

    /// Get our local peer ID
    pub fn local_peer_id(&self) -> &PeerId {
        &self.local_peer_id
    }

    /// Get our local peer ID as string
    pub fn local_peer_id_string(&self) -> String {
        self.local_peer_id.to_string()
    }

    /// Start the network and return a handle for communication
    pub fn start(
        self,
    ) -> Result<(NetworkHandle, mpsc::UnboundedReceiver<NetworkEvent>), NetworkError> {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (command_tx, command_rx) = mpsc::unbounded_channel();

        let local_peer_id = self.local_peer_id.to_string();

        let handle = NetworkHandle {
            command_tx,
            local_peer_id: local_peer_id.clone(),
            listening: Arc::clone(&self.listening),
        };

        // Spawn the network task
        tokio::spawn(async move {
            if let Err(e) = self.run(event_tx, command_rx).await {
                warn!("Network task error: {}", e);
            }
        });

        Ok((handle, event_rx))
    }

    /// Create the libp2p swarm with relay support
    ///
    /// Transport chain: TCP (for relay) -> QUIC (for direct) -> DNS -> Relay Client
    fn create_swarm(&self) -> Result<Swarm<CiderBehaviour>, NetworkError> {
        // Get bootstrap nodes from config (need to own them for the closure)
        let bootstrap_nodes: Vec<String> = self
            .config
            .get_bootstrap_nodes()
            .iter()
            .map(|s| s.to_string())
            .collect();

        let enable_mdns = self.config.enable_mdns;

        let swarm = libp2p::SwarmBuilder::with_existing_identity(self.keypair.clone())
            .with_tokio()
            // TCP first - needed for relay protocol (uses noise+yamux)
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(|e| NetworkError::Transport(e.to_string()))?
            // QUIC for direct connections (has built-in encryption/mux)
            .with_quic()
            // DNS resolution for bootstrap nodes
            .with_dns()
            .map_err(|e| NetworkError::Transport(e.to_string()))?
            // Relay client for NAT traversal (runs over TCP's noise+yamux)
            .with_relay_client(noise::Config::new, yamux::Config::default)
            .map_err(|e| NetworkError::Transport(e.to_string()))?
            .with_behaviour(|keypair, relay_client| {
                // Ping for keep-alive (every 15 seconds)
                let ping = ping::Behaviour::new(
                    ping::Config::new()
                        .with_interval(Duration::from_secs(15))
                        .with_timeout(Duration::from_secs(20)),
                );

                // mDNS for local discovery
                let mdns = enable_mdns
                    .then(|| {
                        mdns::tokio::Behaviour::new(
                            mdns::Config::default(),
                            keypair.public().to_peer_id(),
                        )
                    })
                    .transpose()
                    .map_err(|e| e.to_string())?
                    .into();

                // DCUtR for hole punching
                let dcutr = dcutr::Behaviour::new(keypair.public().to_peer_id());

                // Gossipsub config - tuned for small networks
                // Must satisfy: mesh_outbound_min <= mesh_n_low <= mesh_n <= mesh_n_high
                let gossipsub_config = gossipsub::ConfigBuilder::default()
                    .heartbeat_interval(Duration::from_secs(1))
                    .validation_mode(gossipsub::ValidationMode::Strict)
                    .mesh_outbound_min(0) // Allow functioning with no outbound peers
                    .mesh_n_low(1)
                    .mesh_n(3)
                    .mesh_n_high(6)
                    .gossip_lazy(3)
                    .build()
                    .map_err(|e| e.to_string())?;

                let gossipsub = gossipsub::Behaviour::new(
                    gossipsub::MessageAuthenticity::Signed(keypair.clone()),
                    gossipsub_config,
                )
                .map_err(|e| e.to_string())?;

                // Identify config
                let identify = identify::Behaviour::new(identify::Config::new(
                    "/cider-together/1.0.0".into(),
                    keypair.public(),
                ));

                // Kademlia DHT for peer discovery
                // Use IPFS protocol to leverage the public IPFS DHT network
                let local_peer_id = keypair.public().to_peer_id();
                let store = kad::store::MemoryStore::new(local_peer_id);
                let mut kademlia_config = kad::Config::new(StreamProtocol::new("/ipfs/kad/1.0.0"));
                kademlia_config.set_query_timeout(Duration::from_secs(60));
                // Allow Kademlia to auto-detect mode based on whether we're publicly reachable
                // (Server if reachable, Client if behind NAT)
                kademlia_config.set_kbucket_inserts(kad::BucketInserts::OnConnected);
                let mut kademlia =
                    kad::Behaviour::with_config(local_peer_id, store, kademlia_config);
                // Don't force server mode - let libp2p auto-detect based on connectivity
                // kademlia.set_mode(None) is the default and enables auto-mode

                // Add bootstrap nodes to Kademlia routing table
                for addr_str in &bootstrap_nodes {
                    if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                        // Extract peer ID from the address
                        if let Some(libp2p::multiaddr::Protocol::P2p(peer_id)) = addr.iter().last()
                        {
                            kademlia.add_address(&peer_id, addr.clone());
                        }
                    }
                }

                Ok(CiderBehaviour {
                    ping,
                    relay_client,
                    dcutr,
                    mdns,
                    identify,
                    gossipsub,
                    kademlia,
                })
            })
            .map_err(|e| NetworkError::Transport(e.to_string()))?
            // Longer timeout to keep relay connections alive while waiting for peers
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(300)))
            .build();

        Ok(swarm)
    }

    /// Connect to bootstrap relay nodes for internet connectivity
    fn connect_to_bootstrap_nodes(&self, swarm: &mut Swarm<CiderBehaviour>) {
        for addr_str in self.config.get_bootstrap_nodes() {
            if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                info!("Connecting to bootstrap node: {}", addr);
                if let Err(e) = swarm.dial(addr.clone()) {
                    debug!("Failed to dial bootstrap node {}: {}", addr, e);
                }
            }
        }
    }

    /// Send bootstrap status event
    fn send_bootstrap_status(&self, event_tx: &mpsc::UnboundedSender<NetworkEvent>) {
        let _ = event_tx.send(NetworkEvent::BootstrapStatus {
            connected_bootstrap_nodes: self.connected_bootstrap_peers.len(),
            total_bootstrap_nodes: self.expected_bootstrap_peers.len(),
            relay_connections: self.connected_relays.len(),
            dht_ready: self.dht_bootstrapped,
        });
    }

    /// Run the network event loop
    async fn run(
        mut self,
        event_tx: mpsc::UnboundedSender<NetworkEvent>,
        mut command_rx: mpsc::UnboundedReceiver<NetworkCommand>,
    ) -> Result<(), NetworkError> {
        let mut swarm = self.create_swarm()?;

        // Listen on TCP (for relay connections)
        let ip = if self.config.loopback_only {
            "127.0.0.1"
        } else {
            "0.0.0.0"
        };
        match swarm.listen_on(format!("/ip4/{ip}/tcp/0").parse().unwrap()) {
            Ok(id) => info!("TCP listener started: {:?}", id),
            Err(e) => warn!("Failed to listen on TCP: {:?}", e),
        }

        // Listen on QUIC (for direct connections)
        match swarm.listen_on(format!("/ip4/{ip}/udp/0/quic-v1").parse().unwrap()) {
            Ok(id) => info!("QUIC listener started: {:?}", id),
            Err(e) => warn!("Failed to listen on QUIC: {:?}", e),
        }

        // Connect to bootstrap nodes for internet connectivity
        if self.config.enable_dht {
            self.connect_to_bootstrap_nodes(&mut swarm);
        }

        // Bootstrap the Kademlia DHT
        if !self.config.enable_dht {
            info!("DHT disabled");
        } else if let Err(e) = swarm.behaviour_mut().kademlia.bootstrap() {
            warn!("Failed to bootstrap Kademlia DHT: {:?}", e);
        } else {
            info!("Kademlia DHT bootstrap started");
        }

        // Notify ready
        let _ = event_tx.send(NetworkEvent::Ready {
            peer_id: self.local_peer_id.to_string(),
        });

        let mut maintenance = tokio::time::interval(MAINTENANCE_INTERVAL);
        maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        maintenance.tick().await; // the first tick is immediate

        loop {
            tokio::select! {
                _ = maintenance.tick() => {
                    self.maintain(&mut swarm, &event_tx);
                }
                // Handle swarm events
                event = swarm.select_next_some() => {
                    self.handle_swarm_event(&mut swarm, event, &event_tx);
                }
                // Handle commands
                Some(cmd) = command_rx.recv() => {
                    match cmd {
                        NetworkCommand::CreateRoom { room_code } => {
                            if let Err(e) = self.create_room(&mut swarm, &room_code) {
                                let _ = event_tx.send(NetworkEvent::Error(e.to_string()));
                            } else {
                                info!("Room created");
                                self.announce_addresses(&event_tx);
                            }
                        }
                        NetworkCommand::JoinRoom { room_code } => {
                            if let Err(e) = self.join_room(&mut swarm, &room_code) {
                                let _ = event_tx.send(NetworkEvent::Error(e.to_string()));
                            } else {
                                info!("Joining room");
                                self.announce_addresses(&event_tx);
                            }
                        }
                        NetworkCommand::LeaveRoom => {
                            let _ = self.leave_room(&mut swarm);
                        }
                        NetworkCommand::Broadcast { room_code, message } => {
                            if self.room_code.as_ref() != Some(&room_code) {
                                debug!("Dropping message for a room we left");
                            } else if let Err(e) = self.broadcast(&mut swarm, &message) {
                                debug!("Broadcast error (may be no peers yet): {}", e);
                            }
                        }
                        NetworkCommand::DialPeer { multiaddr } => {
                            match multiaddr.parse::<Multiaddr>() {
                                Ok(addr) => {
                                    info!("Dialing peer at {}", addr);
                                    if let Err(e) = swarm.dial(addr) {
                                        warn!("Failed to dial peer: {}", e);
                                    }
                                }
                                Err(e) => {
                                    warn!("Invalid multiaddr {}: {}", multiaddr, e);
                                }
                            }
                        }
                        NetworkCommand::Shutdown => {
                            info!("Network shutting down");
                            break;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn handle_swarm_event(
        &mut self,
        swarm: &mut Swarm<CiderBehaviour>,
        event: SwarmEvent<CiderBehaviourEvent>,
        event_tx: &mpsc::UnboundedSender<NetworkEvent>,
    ) {
        match event {
            SwarmEvent::NewListenAddr { address, .. } => {
                // Track address with our peer ID appended for dial-ability
                // But don't double-append if it's already there (relay addresses include it)
                let addr_str = address.to_string();
                let peer_id_str = self.local_peer_id.to_string();
                let full_addr = if addr_str.ends_with(&peer_id_str) {
                    addr_str
                } else {
                    format!("{}/p2p/{}", address, self.local_peer_id)
                };
                let is_relay = full_addr.contains("p2p-circuit");

                info!("Listening on {} (relay: {})", full_addr, is_relay);
                {
                    let mut listening = self.listening.write().unwrap();
                    if !listening.contains(&full_addr) {
                        listening.push(full_addr);
                    }
                }

                // Relay addresses show up only after the room was created
                if is_relay {
                    self.announce_addresses(event_tx);
                }
            }

            SwarmEvent::ExpiredListenAddr { address, .. } => {
                self.forget_address(&address);
            }

            // mDNS discovered peers (local network)
            SwarmEvent::Behaviour(CiderBehaviourEvent::Mdns(mdns::Event::Discovered(peers))) => {
                for (peer_id, addr) in peers {
                    if peer_id != self.local_peer_id {
                        info!("mDNS discovered peer: {} at {}", peer_id, addr);
                        self.discovered_peers.insert(peer_id);

                        // Add the peer and dial them
                        swarm.behaviour_mut().gossipsub.add_explicit_peer(&peer_id);
                        if swarm.dial(addr.clone()).is_ok() {
                            debug!("Dialing discovered peer {}", peer_id);
                        }
                    }
                }
            }

            SwarmEvent::Behaviour(CiderBehaviourEvent::Mdns(mdns::Event::Expired(peers))) => {
                for (peer_id, _) in peers {
                    debug!("mDNS peer expired: {}", peer_id);
                    self.discovered_peers.remove(&peer_id);
                    if !swarm.is_connected(&peer_id) {
                        swarm
                            .behaviour_mut()
                            .gossipsub
                            .remove_explicit_peer(&peer_id);
                    }
                }
            }

            // Relay events
            SwarmEvent::Behaviour(CiderBehaviourEvent::RelayClient(
                relay::client::Event::ReservationReqAccepted {
                    relay_peer_id,
                    renewal,
                    limit,
                },
            )) => {
                info!(
                    "Relay reservation {} by {} (limit: {:?})",
                    if renewal { "renewed" } else { "accepted" },
                    relay_peer_id,
                    limit
                );
                self.connected_relays.insert(relay_peer_id);
            }

            SwarmEvent::Behaviour(CiderBehaviourEvent::RelayClient(
                relay::client::Event::OutboundCircuitEstablished {
                    relay_peer_id,
                    limit,
                },
            )) => {
                info!(
                    "Outbound circuit established through relay {} (limit: {:?})",
                    relay_peer_id, limit
                );
            }

            SwarmEvent::Behaviour(CiderBehaviourEvent::RelayClient(
                relay::client::Event::InboundCircuitEstablished { src_peer_id, limit },
            )) => {
                info!(
                    "Inbound circuit established from {} (limit: {:?})",
                    src_peer_id, limit
                );
            }

            // DCUtR events (hole punching)
            SwarmEvent::Behaviour(CiderBehaviourEvent::Dcutr(dcutr::Event {
                remote_peer_id,
                result,
            })) => match result {
                Ok(_) => info!("DCUtR hole punch succeeded with {}", remote_peer_id),
                Err(e) => debug!("DCUtR hole punch failed with {}: {:?}", remote_peer_id, e),
            },

            // Gossipsub messages
            SwarmEvent::Behaviour(CiderBehaviourEvent::Gossipsub(gossipsub::Event::Message {
                propagation_source,
                message,
                ..
            })) => {
                // The forwarder (`propagation_source`) says nothing about who
                // wrote the message. `source` is covered by the signature.
                let Some(author) = message.source else { return };
                let (Some(topic), Some(room_code)) = (&self.room_topic, &self.room_code) else {
                    return;
                };
                if message.topic != topic.hash() {
                    return;
                }
                match serde_json::from_slice::<SyncMessage>(&message.data) {
                    Ok(sync_msg) => {
                        debug!(
                            "Message from {} via {}: {:?}",
                            author, propagation_source, sync_msg
                        );
                        let _ = event_tx.send(NetworkEvent::Message {
                            room_code: room_code.clone(),
                            from: author.to_string(),
                            seq: message.sequence_number,
                            message: sync_msg,
                        });
                    }
                    Err(e) => debug!("Unknown message from {}: {}", author, e),
                }
            }

            // Peer subscribed to topic
            SwarmEvent::Behaviour(CiderBehaviourEvent::Gossipsub(
                gossipsub::Event::Subscribed { peer_id, topic },
            )) => {
                if let Some(our_topic) = &self.room_topic {
                    if topic == our_topic.hash() {
                        info!("Peer {} subscribed to room", peer_id);
                        self.room_peers.insert(peer_id);
                        let _ = event_tx.send(NetworkEvent::PeerSubscribed {
                            room_code: self.room_code.clone().unwrap_or_default(),
                            peer_id: peer_id.to_string(),
                        });
                    }
                }
            }

            // Peer unsubscribed from topic
            SwarmEvent::Behaviour(CiderBehaviourEvent::Gossipsub(
                gossipsub::Event::Unsubscribed { peer_id, topic },
            )) => {
                if let Some(our_topic) = &self.room_topic {
                    if topic == our_topic.hash() {
                        info!("Peer {} unsubscribed from room", peer_id);
                        self.room_peers.remove(&peer_id);
                        let _ = event_tx.send(NetworkEvent::PeerUnsubscribed {
                            room_code: self.room_code.clone().unwrap_or_default(),
                            peer_id: peer_id.to_string(),
                        });
                    }
                }
            }

            SwarmEvent::Behaviour(CiderBehaviourEvent::Identify(identify::Event::Received {
                peer_id,
                info,
                ..
            })) => {
                info!(
                    "Identified peer {} running {} with {} protocols",
                    peer_id,
                    info.protocol_version,
                    info.protocols.len()
                );

                // Log protocols for debugging
                for proto in &info.protocols {
                    debug!("  Protocol: {}", proto.as_ref());
                }

                // Check if this peer supports relay (hop = server side)
                let supports_relay = info.protocols.iter().any(|p| {
                    let proto = p.as_ref();
                    proto.contains("circuit") && proto.contains("relay")
                });

                if supports_relay {
                    // Skip localhost - can't be used for relay
                    let addresses = info
                        .listen_addrs
                        .into_iter()
                        .filter(|a| {
                            let a = a.to_string();
                            !a.contains("127.0.0.1") && !a.contains("/ip6/::1/")
                        })
                        .collect();
                    self.relays.insert(peer_id, addresses);
                    // Identify repeats, one reservation per relay is enough
                    self.request_reservations(swarm);
                } else {
                    debug!(
                        "Peer {} does not support relay (protocols: {:?})",
                        peer_id,
                        info.protocols
                            .iter()
                            .map(|p| p.as_ref())
                            .collect::<Vec<_>>()
                    );
                }
            }

            SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } => {
                info!("Connection established with {} via {:?}", peer_id, endpoint);
                // Add to gossipsub for mesh
                swarm.behaviour_mut().gossipsub.add_explicit_peer(&peer_id);

                // Track bootstrap node connections
                if self.expected_bootstrap_peers.contains(&peer_id) {
                    info!("Connected to bootstrap node: {}", peer_id);
                    self.connected_bootstrap_peers.insert(peer_id);
                    self.send_bootstrap_status(event_tx);
                }
            }

            // One of several connections closing (e.g. relayed after a
            // successful hole punch) does not mean the peer is gone
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                debug!("Connection closed with {}", peer_id);
                // Keep redialing people in our room and on our network only
                if !self.room_peers.contains(&peer_id) && !self.discovered_peers.contains(&peer_id)
                {
                    swarm
                        .behaviour_mut()
                        .gossipsub
                        .remove_explicit_peer(&peer_id);
                }
                self.relays.remove(&peer_id);
                self.room_peers.remove(&peer_id);
                self.connected_relays.remove(&peer_id);

                // Track bootstrap node disconnections
                if self.connected_bootstrap_peers.remove(&peer_id) {
                    warn!("Disconnected from bootstrap node: {}", peer_id);
                    self.send_bootstrap_status(event_tx);
                }
            }

            SwarmEvent::OutgoingConnectionError { peer_id, error, .. } => {
                if let Some(peer) = peer_id {
                    warn!("Failed to connect to {}: {}", peer, error);
                } else {
                    warn!("Outgoing connection error: {}", error);
                }
            }

            SwarmEvent::ListenerError { listener_id, error } => {
                warn!("Listener {} error: {}", listener_id, error);
                // This can happen when relay reservation fails
                // The swarm will automatically retry with other listeners
            }

            SwarmEvent::ListenerClosed {
                listener_id,
                reason,
                addresses,
            } => {
                // `maintain` asks again if this was the last one
                self.relay_listeners.remove(&listener_id);
                for address in &addresses {
                    self.forget_address(address);
                }
                let addr_str = addresses
                    .iter()
                    .map(|a| a.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                match reason {
                    Ok(()) => debug!("Listener {} closed normally ({})", listener_id, addr_str),
                    Err(e) => warn!(
                        "Listener {} closed with error: {} ({})",
                        listener_id, e, addr_str
                    ),
                }
            }

            // Kademlia DHT events
            SwarmEvent::Behaviour(CiderBehaviourEvent::Kademlia(event)) => {
                match event {
                    kad::Event::RoutingUpdated {
                        peer, is_new_peer, ..
                    } => {
                        info!(
                            "Kademlia routing updated: peer={}, new={}",
                            peer, is_new_peer
                        );
                    }
                    kad::Event::ModeChanged { new_mode } => {
                        info!("Kademlia mode changed to: {:?}", new_mode);
                    }
                    kad::Event::OutboundQueryProgressed {
                        id,
                        result,
                        stats,
                        step,
                    } => {
                        debug!(
                            "Kademlia query {:?} progressed: step={:?}, stats={:?}",
                            id, step, stats
                        );
                        match result {
                            kad::QueryResult::Bootstrap(Ok(kad::BootstrapOk {
                                peer,
                                num_remaining,
                            })) => {
                                info!(
                                    "Kademlia bootstrap progress: peer={}, remaining={}",
                                    peer, num_remaining
                                );
                                if num_remaining == 0 {
                                    info!("Kademlia bootstrap complete!");
                                    self.dht_bootstrapped = true;
                                    self.send_bootstrap_status(event_tx);
                                }
                            }
                            kad::QueryResult::Bootstrap(Err(e)) => {
                                warn!("Kademlia bootstrap error: {:?}", e);
                                // Don't set dht_bootstrapped on failure - will retry
                            }
                            kad::QueryResult::GetProviders(Ok(
                                kad::GetProvidersOk::FoundProviders { providers, .. },
                            )) => {
                                info!("DHT found {} providers for room", providers.len());
                                for provider in providers {
                                    if provider != self.local_peer_id {
                                        debug!("Found room provider: {}", provider);
                                        // Add to gossipsub and try to connect
                                        swarm
                                            .behaviour_mut()
                                            .gossipsub
                                            .add_explicit_peer(&provider);
                                        // Dial the peer through known addresses
                                        if let Err(e) = swarm.dial(provider) {
                                            debug!("Failed to dial provider {}: {}", provider, e);
                                        }
                                    }
                                }
                            }
                            kad::QueryResult::GetProviders(Ok(
                                kad::GetProvidersOk::FinishedWithNoAdditionalRecord { .. },
                            )) => {
                                debug!("DHT provider search finished");
                            }
                            kad::QueryResult::GetProviders(Err(e)) => {
                                debug!("DHT get providers error: {:?}", e);
                            }
                            kad::QueryResult::StartProviding(Ok(kad::AddProviderOk { key })) => {
                                info!(
                                    "DHT: Now providing room {:?}",
                                    String::from_utf8_lossy(key.as_ref())
                                );
                            }
                            kad::QueryResult::StartProviding(Err(e)) => {
                                warn!("DHT start providing error: {:?}", e);
                            }
                            kad::QueryResult::GetClosestPeers(Ok(ok)) => {
                                info!("DHT GetClosestPeers: found {} peers", ok.peers.len());
                            }
                            kad::QueryResult::GetClosestPeers(Err(e)) => {
                                warn!("DHT GetClosestPeers error: {:?}", e);
                            }
                            other => {
                                debug!("DHT query result: {:?}", other);
                            }
                        }
                    }
                    kad::Event::InboundRequest { request } => {
                        debug!("Kademlia inbound request: {:?}", request);
                    }
                    kad::Event::UnroutablePeer { peer } => {
                        debug!("Kademlia unroutable peer: {}", peer);
                    }
                    kad::Event::PendingRoutablePeer { peer, address } => {
                        debug!("Kademlia pending routable peer: {} at {}", peer, address);
                    }
                    kad::Event::RoutablePeer { peer, address } => {
                        info!("Kademlia routable peer: {} at {}", peer, address);
                    }
                }
            }

            _ => {}
        }
    }

    /// Publish our relay addresses, so people can join over the internet.
    /// Local addresses stay private.
    fn announce_addresses(&mut self, event_tx: &mpsc::UnboundedSender<NetworkEvent>) {
        if self.room_topic.is_none() {
            return;
        }
        let addresses: Vec<String> = self
            .listening
            .read()
            .unwrap()
            .iter()
            .filter(|a| a.contains("p2p-circuit"))
            .cloned()
            .collect();
        if !addresses.is_empty() {
            self.last_announce = Instant::now();
            let _ = event_tx.send(NetworkEvent::ListeningAddresses { addresses });
        }
    }

    fn forget_address(&self, address: &Multiaddr) {
        let address = address.to_string();
        self.listening
            .write()
            .unwrap()
            .retain(|a| *a != address && *a != format!("{}/p2p/{}", address, self.local_peer_id));
    }

    /// Ask every connected relay that we have no reservation at (or that lost
    /// it) to accept connections for us
    fn request_reservations(&mut self, swarm: &mut Swarm<CiderBehaviour>) {
        for (relay, addresses) in &self.relays {
            if self.relay_listeners.values().any(|r| r == relay) {
                continue;
            }
            info!("Requesting reservation at relay {}", relay);
            for address in addresses {
                // /ip4/.../tcp/.../p2p/RELAY_ID/p2p-circuit
                let address = address
                    .clone()
                    .with(libp2p::multiaddr::Protocol::P2p(*relay))
                    .with(libp2p::multiaddr::Protocol::P2pCircuit);
                match swarm.listen_on(address.clone()) {
                    Ok(id) => {
                        self.relay_listeners.insert(id, *relay);
                    }
                    Err(e) => warn!("Failed to listen on relay {}: {}", address, e),
                }
            }
        }
    }

    /// Reconnect to lost relays and keep the signaling entry fresh
    fn maintain(
        &mut self,
        swarm: &mut Swarm<CiderBehaviour>,
        event_tx: &mpsc::UnboundedSender<NetworkEvent>,
    ) {
        if self.config.enable_dht && self.connected_bootstrap_peers.is_empty() {
            info!("No bootstrap node connected, dialing again");
            self.connect_to_bootstrap_nodes(swarm);
        }
        self.request_reservations(swarm);
        if self.last_announce.elapsed() > REANNOUNCE_INTERVAL {
            self.announce_addresses(event_tx);
        }
    }

    /// Create a room and subscribe to its topic
    fn create_room(
        &mut self,
        swarm: &mut Swarm<CiderBehaviour>,
        room_code: &str,
    ) -> Result<(), NetworkError> {
        if self.room_topic.is_some() {
            return Err(NetworkError::AlreadyInRoom);
        }

        let topic = gossipsub::IdentTopic::new(format!("cider-room-{}", room_code));

        swarm
            .behaviour_mut()
            .gossipsub
            .subscribe(&topic)
            .map_err(|e| NetworkError::Libp2p(e.to_string()))?;

        // Advertise this room in the DHT so others can find us
        let room_key = kad::RecordKey::new(&format!("cider-room-{}", room_code));
        if let Err(e) = swarm
            .behaviour_mut()
            .kademlia
            .start_providing(room_key.clone())
        {
            warn!("Failed to start providing room in DHT: {:?}", e);
        } else {
            info!("DHT: Advertising room {} to the network", room_code);
        }

        info!("Created and subscribed to room: {}", room_code);
        self.room_topic = Some(topic);
        self.room_code = Some(room_code.to_string());
        self.room_peers.clear();

        Ok(())
    }

    /// Join a room by subscribing to its topic
    fn join_room(
        &mut self,
        swarm: &mut Swarm<CiderBehaviour>,
        room_code: &str,
    ) -> Result<(), NetworkError> {
        if self.room_topic.is_some() {
            return Err(NetworkError::AlreadyInRoom);
        }

        let topic = gossipsub::IdentTopic::new(format!("cider-room-{}", room_code));

        swarm
            .behaviour_mut()
            .gossipsub
            .subscribe(&topic)
            .map_err(|e| NetworkError::Libp2p(e.to_string()))?;

        // Search DHT for peers in this room
        let room_key = kad::RecordKey::new(&format!("cider-room-{}", room_code));
        swarm
            .behaviour_mut()
            .kademlia
            .get_providers(room_key.clone());
        info!("DHT: Searching for peers in room {}", room_code);

        // Also advertise ourselves so others can find us
        if let Err(e) = swarm.behaviour_mut().kademlia.start_providing(room_key) {
            warn!("Failed to start providing room in DHT: {:?}", e);
        }

        info!("Joined room: {}", room_code);
        self.room_topic = Some(topic);
        self.room_code = Some(room_code.to_string());
        self.room_peers.clear();

        Ok(())
    }

    /// Leave the current room
    fn leave_room(&mut self, swarm: &mut Swarm<CiderBehaviour>) -> Result<(), NetworkError> {
        if let Some(topic) = self.room_topic.take() {
            let _ = swarm.behaviour_mut().gossipsub.unsubscribe(&topic);
            info!("Left room");
        }

        // Stop providing in DHT
        if let Some(code) = self.room_code.take() {
            let room_key = kad::RecordKey::new(&format!("cider-room-{}", code));
            swarm.behaviour_mut().kademlia.stop_providing(&room_key);
            info!("DHT: Stopped advertising room {}", code);
        }

        self.room_peers.clear();
        Ok(())
    }

    /// Broadcast a message to the room
    fn broadcast(
        &self,
        swarm: &mut Swarm<CiderBehaviour>,
        message: &SyncMessage,
    ) -> Result<(), NetworkError> {
        let topic = self.room_topic.as_ref().ok_or(NetworkError::NotInRoom)?;

        let data = serde_json::to_vec(message).map_err(|e| NetworkError::Libp2p(e.to_string()))?;

        swarm
            .behaviour_mut()
            .gossipsub
            .publish(topic.clone(), data)
            .map_err(|e| NetworkError::Libp2p(e.to_string()))?;

        Ok(())
    }
}

impl Default for NetworkManager {
    fn default() -> Self {
        Self::new().expect("Failed to create NetworkManager")
    }
}
