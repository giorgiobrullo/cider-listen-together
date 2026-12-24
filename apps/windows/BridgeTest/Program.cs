// Checks that the generated C# bridge and the Rust library fit together.
// Does not need Cider or a network:
//   cargo build --release -p cider-core && dotnet run --project apps/windows/BridgeTest
using System.Collections.Concurrent;
using uniffi.cider_core;

void Check(string what, bool ok)
{
    Console.WriteLine($"{(ok ? "ok  " : "FAIL")} {what}");
    if (!ok) Environment.Exit(1);
}

var ui = new Ui();
using var session = new Session();
session.SetCallback(ui);
session.SetSignalingUrl("http://127.0.0.1:9");
session.SetBootstrapNodes(new[] { "/ip4/127.0.0.1/tcp/9" });
Check("no room at first", !session.IsInRoom() && session.GetRoomState() == null);

var code = session.CreateRoom("Ädä 🎵");
var room = session.GetRoomState();
Check($"room {code}", code.Length == 9 && session.IsHost() && room != null);
Check("name survives", room!.Participants.Length == 1 && room.Participants[0].DisplayName == "Ädä 🎵");
Check("callbacks arrive", SpinWait.SpinUntil(() => ui.Rooms.Any(r => r.RoomCode == room.RoomCode), 5000));

// Callbacks have to survive a garbage collection
GC.Collect();
GC.WaitForPendingFinalizers();

try
{
    session.JoinRoom("bad", "x");
    Check("a second room is refused", false);
}
catch (CoreException.AlreadyInRoom)
{
    Check("a second room is refused", true);
}
session.LeaveRoom();
Check("left", !session.IsInRoom() && SpinWait.SpinUntil(() => ui.Disconnected, 5000));

try
{
    session.JoinRoom("bad", "x");
    Check("a bad code is refused", false);
}
catch (CoreException.NetworkException e)
{
    Check($"a bad code is refused: {e.v1}", true);
}
Console.WriteLine("The bridge works");

class Ui : SessionCallback
{
    public readonly ConcurrentQueue<RoomState> Rooms = new();
    public volatile bool Disconnected;
    public void OnRoomStateChanged(RoomState state) => Rooms.Enqueue(state);
    public void OnTrackChanged(TrackInfo? track) { }
    public void OnPlaybackChanged(PlaybackState playback) { }
    public void OnParticipantJoined(Participant participant) { }
    public void OnParticipantLeft(string peerId) { }
    public void OnRoomEnded(string reason) { }
    public void OnError(string message) { }
    public void OnConnected() { }
    public void OnDisconnected() => Disconnected = true;
    public void OnSyncStatus(SyncStatus status) { }
}
