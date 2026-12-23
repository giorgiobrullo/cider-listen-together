# Room protocol in TLA+

`RoomProtocol.tla` models who is host, how the role is handed over, and which playback messages a listener applies. The network may delay, reorder, repeat or lose any message, and one member of the room (`Evil`) sends whatever it likes under its own name.

| Property | Meaning |
|---|---|
| `Authority` | Everybody's host was put there by an unbroken chain of transfers |
| `OneHostPerTerm` | Never two hosts for the same term |
| `PlaybackInOrder` | Nobody goes back to an older state of the same host |
| `OnlyHostsObeyed` | Nobody obeys playback written by an outsider |
| `Converges` | If transfers are delivered, everybody ends up with the same host |

Run it with [tla2tools.jar](https://github.com/tlaplus/tlaplus/releases):

```bash
java -cp tla2tools.jar tlc2.TLC -config Fixed.cfg RoomProtocol.tla
java -cp tla2tools.jar tlc2.TLC -config Convergence.cfg RoomProtocol.tla
```

Both finish in seconds. To see what went wrong in 1.2.0, set `TrustVia = TRUE`, `PinHost = FALSE` or `UseSeq = FALSE` in `Fixed.cfg`: each one yields a counterexample.

The model has three honest peers and at most three transfers. It does not cover the network code, timing, or somebody who knows the room code and answers a joiner before the host does. The rules are implemented in `cider-core/src/sync/state.rs`, whose tests replay random deliveries against the real code.
