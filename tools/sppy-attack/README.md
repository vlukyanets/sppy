# sppy-attack

Hostile and broken traffic against a sppy server, or the sppy app, to see that they hold.
**Use it only against servers and apps of your own.**

It is not part of the repository's Cargo workspace: CI and the release builds never build
it. Build and run it by hand:

```sh
cd tools/sppy-attack
cargo run --release -- --help
```

## Against a server

Every attack takes an invite link of the server (`sppys://`; the pin is not checked, it is
your own server). Some join the room: run them against a room you can spare.

```sh
sppy-attack all 'sppys://host:8740/<invite>#<pin>' --host-link 'sppys://host:8740/<host>#<pin>'
```

`all` runs each attack below and ends with a summary; it exits with 1 if any found a
weakness. One at a time: `sppy-attack <attack> <link>`.

| Attack | What it does | Expected |
|---|---|---|
| `plain` | a WebSocket without TLS | refused |
| `tokens` | guessed tokens, another protocol version | all refused |
| `hello-fuzz` | huge, empty, invisible or multi-line nicknames; broken first messages | none get in |
| `garbage` | a joined client sending unreadable messages again and again | its session is gone after 3 |
| `flood` | a joined client sending as fast as it can | dropped |
| `amplify` | a guest flipping Ready; another counts what reaches it | a few room messages, not one per flip |
| `playlist` | tricky links (`\@`, user names, `file:`, `javascript:`), too many changes | links refused, changes limited |
| `spoof` | chat with a line break and a direction override | arrives as one plain line |
| `lag` | claims of being an hour, then 30 s behind (`--host-link` turns *Room waits* on) | an hour ignored, 30 s by at most 5 s every 5 s |
| `media` | `/media` without or with a wrong token, made-up ids, a range past the end, 50 downloads | nothing without a token |
| `pending` | WebSockets that never say Hello | 8 per address, closed after 5 s (or sooner, to make way for newer ones) |
| `slowloris` | requests whose headers never end | closed after 10 s |
| `conn-flood` | 300 idle TCP connections | 8 per address (64 once they show a token) |

`lag` and `media` add a file of the server's library to the playlist (they need one shared
folder with a video), and `lag` presses Play.

## Against the app

```sh
sppy-attack fake-server --listen 127.0.0.1:18799
```

Join the `sppys://127.0.0.1:18799/any-token#<pin>` link it prints (it makes a certificate
of its own at every start) from the app. The fake server answers with a
welcome full of tricky values, then sends links the player could read differently, paths
up, a 1 MB chat line, lines that pass for two people, unknown and broken messages, a
library a thousand folders deep. The app should not crash or hang, should ask before
opening any of the links and refuse the ones that are not plain http(s).
