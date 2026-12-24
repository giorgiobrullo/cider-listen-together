import SwiftUI

struct RoomView: View {
    @EnvironmentObject var appState: AppState

    var body: some View {
        VStack(spacing: 20) {
            // Cider disconnected banner
            if appState.ciderDisconnected {
                CiderDisconnectedBanner()
            }

            // Room Code
            if let roomState = appState.roomState {
                RoomCodeView(code: roomState.roomCode)
            }

            // Now Playing
            NowPlayingCard()

            // Playback Controls (host only)
            if appState.isHost {
                PlaybackControlsView()
            }

            // Participants
            if let roomState = appState.roomState {
                ParticipantsView(participants: roomState.participants)
            }

            // Queue
            if let roomState = appState.roomState, !roomState.queue.isEmpty {
                QueueView(tracks: roomState.queue)
            }
        }
        .frame(maxWidth: .infinity)
    }
}

struct CiderDisconnectedBanner: View {
    @EnvironmentObject var appState: AppState

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundColor(.orange)

            VStack(alignment: .leading, spacing: 1) {
                Text("Cider disconnected")
                    .font(.caption)
                    .foregroundColor(.primary)

                Text("Retrying...")
                    .font(.caption2)
                    .foregroundColor(.secondary)
            }

            Spacer()

            Button("Retry Now") {
                Task {
                    await appState.checkCiderConnection()
                }
            }
            .font(.caption)
            .buttonStyle(.glass)
            .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .glassEffect(.regular, in: .rect(cornerRadius: 12))
    }
}

struct RoomCodeView: View {
    let code: String
    @State private var copied = false

    var formattedCode: String {
        if code.count == 8 {
            let index = code.index(code.startIndex, offsetBy: 4)
            return "\(code[..<index])-\(code[index...])"
        }
        return code
    }

    var body: some View {
        Button(action: copyCode) {
            HStack(spacing: 6) {
                Text(formattedCode)
                    .font(.system(.title3, design: .monospaced, weight: .semibold))
                    .foregroundColor(.primary)

                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .font(.caption)
                    .foregroundColor(.secondary)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            .glassEffect(.regular, in: .capsule)
        }
        .buttonStyle(.plain)
    }

    private func copyCode() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(formattedCode, forType: .string)

        withAnimation {
            copied = true
        }

        DispatchQueue.main.asyncAfter(deadline: .now() + 2) {
            withAnimation {
                copied = false
            }
        }
    }
}

struct PlaybackControlsView: View {
    @EnvironmentObject var appState: AppState

    var body: some View {
        HStack(spacing: 24) {
            Button(action: { appState.previous() }) {
                Image(systemName: "backward.fill")
                    .font(.title3)
            }
            .buttonStyle(.plain)
            .foregroundColor(.primary)

            Button(action: togglePlayPause) {
                Image(systemName: isPlaying ? "pause.fill" : "play.fill")
                    .font(.title)
            }
            .buttonStyle(.plain)
            .foregroundColor(.primary)

            Button(action: { appState.next() }) {
                Image(systemName: "forward.fill")
                    .font(.title3)
            }
            .buttonStyle(.plain)
            .foregroundColor(.primary)
        }
        .padding(.vertical, 8)
    }

    private var isPlaying: Bool {
        appState.isPlaying
    }

    private func togglePlayPause() {
        if isPlaying {
            appState.pause()
        } else {
            appState.play()
        }
    }
}

struct ParticipantsView: View {
    @EnvironmentObject var appState: AppState
    let participants: [Participant]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Listening (\(participants.count))")
                .font(.caption)
                .foregroundColor(.secondary)

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(participants, id: \.peerId) { participant in
                        if appState.isHost && !participant.isHost {
                            Menu {
                                Button("Make Host") {
                                    appState.transferHost(to: participant.peerId)
                                }
                            } label: {
                                ParticipantBadge(participant: participant)
                            }
                            .menuStyle(.button)
                            .buttonStyle(.plain)
                            .menuIndicator(.hidden)
                            .help("Click to make \(participant.displayName) the host")
                        } else {
                            ParticipantBadge(participant: participant)
                        }
                    }
                }
            }
        }
    }
}

struct ParticipantBadge: View {
    let participant: Participant

    var body: some View {
        HStack(spacing: 5) {
            // Avatar
            Circle()
                .fill(avatarColor)
                .frame(width: 22, height: 22)
                .overlay(
                    Text(initials)
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundColor(.white)
                )

            // Name
            Text(participant.displayName)
                .font(.caption)
                .foregroundColor(.primary)
                .lineLimit(1)

            // Host badge
            if participant.isHost {
                Image(systemName: "star.fill")
                    .font(.system(size: 8))
                    .foregroundColor(.orange)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 5)
        .glassEffect(.regular, in: .capsule)
    }

    private var initials: String {
        let words = participant.displayName.split(separator: " ")
        if words.count >= 2 {
            return "\(words[0].prefix(1))\(words[1].prefix(1))".uppercased()
        }
        return String(participant.displayName.prefix(2)).uppercased()
    }

    private var avatarColor: Color {
        // The same for everybody (Swift's own hash differs on every launch)
        let hash = participant.displayName.utf8.reduce(UInt32(5381)) { $0 &* 33 &+ UInt32($1) }
        let hue = Double(hash % 360) / 360.0
        return Color(hue: hue, saturation: 0.5, brightness: 0.6)
    }
}

struct QueueView: View {
    let tracks: [TrackInfo]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Up Next (\(tracks.count))")
                .font(.caption)
                .foregroundColor(.secondary)

            VStack(spacing: 2) {
                ForEach(Array(tracks.prefix(10).enumerated()), id: \.offset) { _, track in
                    QueueTrackRow(track: track)
                }
                if tracks.count > 10 {
                    Text("+ \(tracks.count - 10) more")
                        .font(.caption2)
                        .foregroundColor(.secondary)
                        .padding(.leading, 8)
                        .padding(.top, 2)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct QueueTrackRow: View {
    let track: TrackInfo

    var body: some View {
        HStack(spacing: 8) {
            AsyncImage(url: URL(string: track.artworkUrl)) { phase in
                switch phase {
                case .success(let image):
                    image.resizable().aspectRatio(contentMode: .fill)
                default:
                    Image(systemName: "music.note")
                        .font(.caption2)
                        .foregroundColor(.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(width: 32, height: 32)
            .cornerRadius(4)

            VStack(alignment: .leading, spacing: 1) {
                Text(track.name)
                    .font(.caption)
                    .lineLimit(1)

                Text(track.artist)
                    .font(.caption2)
                    .foregroundColor(.secondary)
                    .lineLimit(1)
            }

            Spacer()

            Text(formatDuration(ms: track.durationMs))
                .font(.caption2)
                .foregroundColor(.secondary)
                .monospacedDigit()
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 3)
    }

    private func formatDuration(ms: UInt64) -> String {
        let secs = ms / 1000
        let m = secs / 60
        let s = secs % 60
        return String(format: "%d:%02d", m, s)
    }
}

#Preview {
    RoomView()
        .environmentObject(AppState())
        .frame(width: 400, height: 500)
        .padding()
}
