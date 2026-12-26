# Cider Listen Together

[![Rust](https://img.shields.io/badge/Rust-f74c00?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Swift](https://img.shields.io/badge/Swift-FA7343?style=for-the-badge&logo=swift&logoColor=white)](https://swift.org/)
[![C#](https://img.shields.io/badge/C%23-512BD4?style=for-the-badge&logo=csharp&logoColor=white)](https://docs.microsoft.com/en-us/dotnet/csharp/)
[![macOS](https://img.shields.io/badge/macOS-000000?style=for-the-badge&logo=apple&logoColor=white)](https://developer.apple.com/macos/)
[![Windows](https://img.shields.io/badge/Windows-0078D4?style=for-the-badge&logo=windows&logoColor=white)](https://www.microsoft.com/windows)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=for-the-badge&logo=linux&logoColor=black)](https://www.gtk.org/)
[![libp2p](https://img.shields.io/badge/libp2p-469EA2?style=for-the-badge&logo=libp2p&logoColor=white)](https://libp2p.io/)
[![Relay](https://img.shields.io/uptimerobot/status/m802156379-276a215c7896ece157c9a450?style=for-the-badge&label=Relay)](https://stats.uptimerobot.com/FvhdrIGkHE)

Listen to music together with friends using [Cider](https://cider.sh). One person hosts a room, others join, and everyone's music stays in sync.

## Features

- **P2P Sync** - Direct peer-to-peer connection via libp2p, or through a relay when routers block it
- **Cross-Platform** - Native apps for macOS (SwiftUI), Windows (WinUI 3) and Linux (GTK 4)
- **Real-time** - Sub-second synchronization

## Install

| System | Command |
|---|---|
| **macOS** 26+ | `brew install giorgiobrullo/tap/cider-together` |
| **Arch**, Omarchy, CachyOS | `curl -fLo /tmp/cider-together.pkg.tar.zst https://github.com/giorgiobrullo/cider-listen-together/releases/latest/download/cider-together-x86_64.pkg.tar.zst && sudo pacman -U /tmp/cider-together.pkg.tar.zst` |
| **Ubuntu** 24.04+, Linux Mint 22+, **Debian** 13+ | `wget -O /tmp/cider-together.deb https://github.com/giorgiobrullo/cider-listen-together/releases/latest/download/cider-together-amd64.deb && sudo apt install /tmp/cider-together.deb` |
| **Fedora** and other Linux (Flatpak) | `curl -fLo /tmp/cider-together.flatpak https://github.com/giorgiobrullo/cider-listen-together/releases/latest/download/cider-together-x86_64.flatpak && flatpak install --user /tmp/cider-together.flatpak` |

For Windows, or a `.dmg` for macOS, download from the [latest release](https://github.com/giorgiobrullo/cider-listen-together/releases/latest).

The Linux app is new and needs a 64-bit Intel or AMD PC. To update it, run the same command again.

## How It Works

1. Everyone needs [Cider](https://cider.sh) running with an Apple Music subscription
2. One person creates a room and shares the 8-character code
3. Others join with the code
4. The host controls playback, everyone stays in sync
5. To hand over, the host clicks a listener and picks **Make Host**

## Privacy

The relay sees the IP address of connected apps and which of them share a room. It counts people, rooms and app versions, and never logs or stores IP addresses, room codes, names or songs. Messages it passes on between two people are encrypted.

## Building

### Prerequisites

- [Rust](https://rustup.rs/) (1.70+)
- Xcode 26+ (for macOS)
- Visual Studio 2026 with .NET 10 and Windows App SDK (for Windows)
- GTK 4.12+ and libadwaita 1.5+, with their development files (for Linux)

### macOS

```bash
# Build Rust library and generate Swift bindings
make macos

# Open in Xcode
make xcode
```

### Windows

```bash
# Build Rust library and generate C# bindings
make windows

# Open in Visual Studio
start apps/windows/CiderTogether/CiderTogether.sln
```

### Linux

```bash
# Ubuntu 24.04+ or Debian 13+
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev

cargo run --release -p cider-together

# Make a .deb and an Arch package, and a Flatpak if flatpak, appstream-compose and org.gnome.Platform//51 are installed
apps/linux/package.sh 1.4.0 target/release/cider-together dist
```

### Rebuild Core Library

After making changes to `cider-core/`:

```bash
# Rebuild and copy to both platforms
make all
```

## Project Structure

```
cider-listen-together/
├── cider-core/              # Rust core library
│   ├── src/
│   │   ├── player.rs        # Local Cider, API v1 and v2
│   │   ├── follower.rs      # Makes a listener's Cider follow the host
│   │   ├── clock.rs         # Estimates the host's clock
│   │   ├── network/         # libp2p P2P networking
│   │   ├── sync/            # Sync protocol
│   │   └── ffi/             # uniffi bindings
├── apps/
│   ├── macos/               # SwiftUI app
│   ├── windows/             # WinUI 3 app
│   └── linux/               # GTK 4 app, uses the core directly
├── formal/                  # TLA+ model of the room protocol
└── Makefile                 # Build commands
```

## Cider API

This app uses Cider's REST API on `localhost:10767`, through the [cider-api](https://github.com/giorgiobrullo/cider-api) crate.

With Cider 4 on macOS, press **Connect with Cider** and approve the request. Otherwise:
1. Enable the API in Cider: Settings → Connectivity → Manage External Application Access
2. Generate an API token (or disable authentication for local use)

<details>
<summary><h2>Nerd mode</h2></summary>

### Build Pipeline

![Build Pipeline](docs/diagrams/build-pipeline.svg)

### libp2p Protocol Stack

The `CiderBehaviour` struct composes 6 libp2p protocols:

![libp2p Protocol Stack](docs/diagrams/libp2p-stack.svg)

### Peer Discovery: 2-Layer Strategy

![Peer Discovery](docs/diagrams/peer-discovery.svg)

> **Architecture note:** This is a WebRTC-style architecture using libp2p primitives. The signaling layer (ntfy.sh) exchanges relay addresses, the relay server enables NAT traversal, and DCUtR performs hole punching for direct connections.

### Connection Flow

![Connection Flow](docs/diagrams/connection-flow.svg)

### SyncMessage Protocol

All messages are JSON-serialized and sent via Gossipsub to topic `cider-room-{code}`:

```rust
pub enum SyncMessage {
    // Room Management
    RoomState { room_code, host_peer_id, participants, current_track, playback, term },
    JoinRequest { display_name },
    JoinResponse { accepted, room_code, reason },
    ParticipantJoined(Participant),
    ParticipantLeft { peer_id },
    TransferHost { new_host_peer_id, term },

    // Playback (host → listeners)
    Play { track: TrackInfo, position_ms, timestamp_ms },
    Pause { position_ms, timestamp_ms },
    Seek { position_ms, timestamp_ms },
    TrackChange { track: TrackInfo, position_ms, timestamp_ms },

    // Clock Sync (RTT measurement)
    Ping { sent_at_ms },
    Pong { ping_sent_at_ms, received_at_ms },

    // Periodic
    Heartbeat { track_id, playback: PlaybackInfo },

    // Queue
    QueueUpdate { queue },
    QueueAdd { song_id, requested_by },
}
```

### Who is in charge

Messages count by their signed author, never by the peer that forwarded them. Each host transfer starts a new *term* and is valid only if it was written by the host of the term before. Playback messages older than the last one applied are dropped, using gossipsub's signed sequence numbers.

These rules are specified in TLA+ in [`formal/`](formal/) and checked exhaustively for small rooms. The same model with the rules of version 1.2.0 switched on finds an attack or a rollback within seconds.

### Playback Sync Algorithm

Listeners use an adaptive **seek calibrator** (EMA-based) that learns the optimal offset:

![Playback Sync Algorithm](docs/diagrams/playback-sync.svg)

The calibrator starts at 500ms offset and converges to the actual Cider buffer latency (~700ms typical).

### Component Architecture

![Component Architecture](docs/diagrams/component-architecture.svg)

### Relay Server Architecture

![Relay Server Architecture](docs/diagrams/relay-server.svg)

- Install it with [`deploy/install.sh`](relay-server/deploy/install.sh). Set `METRICS_ADDR` to a private address for Prometheus metrics at `/metrics`.
- The apps only accept the relay whose ID is built in. Back up `keypair.bin`, a new key locks every app out.
- `cargo run -p cider-core --example relay_check` connects two apps through the live relay.

### Key Files

| Layer | File | What it does |
|-------|------|--------------|
| **FFI** | [`ffi/session.rs`](cider-core/src/ffi/session.rs) | `Session` object exported to Swift/C# via UniFFI |
| **FFI** | [`ffi/types.rs`](cider-core/src/ffi/types.rs) | `SessionCallback` trait for Rust→Native async events |
| **Network** | [`network/behaviour.rs`](cider-core/src/network/behaviour.rs) | `CiderBehaviour` struct + event loop |
| **Network** | [`network/signaling.rs`](cider-core/src/network/signaling.rs) | ntfy.sh HTTP client for address exchange |
| **Network** | [`network/room_code.rs`](cider-core/src/network/room_code.rs) | 8-char room code generation (Base32 Crockford) |
| **Sync** | [`sync/protocol.rs`](cider-core/src/sync/protocol.rs) | `SyncMessage` enum definitions |
| **Cider** | [`player.rs`](cider-core/src/player.rs) | Local Cider through API v2, or v1 on older versions |
| **Sync** | [`follower.rs`](cider-core/src/follower.rs) | Corrects the listener's Cider when it differs from the host |
| **Rooms** | [`ffi/room_tasks.rs`](cider-core/src/ffi/room_tasks.rs) | Background tasks of a room, tied to our role in it |
| **Relay** | [`relay-server/src/network.rs`](relay-server/src/network.rs) | Dedicated relay server implementation |
| **macOS** | [`AppState.swift`](apps/macos/CiderTogether/CiderTogether/Models/AppState.swift) | `@MainActor` observable state machine |

</details>
