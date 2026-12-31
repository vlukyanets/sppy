# sppy-attack

Hostile and broken traffic against a sppy server, or the sppy app, to see that they hold.
**Use it only against servers and apps of your own.**

It is not part of the repository's Cargo workspace, and no release contains it. CI runs all
the server attacks at every push and pull request (`run-local.sh`); the same here, in about a
minute and a half on Linux:

```sh
tools/sppy-attack/run-local.sh
```

It builds the server and the attacks, starts two servers of its own on 127.0.0.1 with their
data in a temporary directory, and fails if an attack finds a weakness or has nothing to judge.
By hand:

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
weakness, and with 2 if any could not run (the room full, say). With `--strict`, an attack
that had nothing to judge (INFO) could not run either. `--part waits` and `--part rest` are
its two halves, for two servers at the same time. One at a time: `sppy-attack <attack> <link>`.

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
| `lag` | claims of being an hour, 30 s, then 3 s behind, or ahead (`--host-link` turns *Room waits* on) | only the 3 s stop the room, for a second every 5 s; it never goes back |
| `never-there` | a guest always catching up with the room that waits, and never there (`--host-link` as for `lag`) | a stop ends by itself; *Start without them* and *Don't wait* work; the third one is told to who controls the room |
| `fake-stall` | a guest pretending to buffer, shortly again and again, then for ever | short ones stop nobody; started without them, the room is not held by the same stall |
| `ghosts` | three guests who hold up a start and vanish without a Bye | the item starts |
| `media` | `/media` without or with a wrong token, `/library` without one, made-up ids, a range past the end, 50 downloads | nothing without a token |
| `pending` | WebSockets that never say Hello | 32 per address, closed after 5 s (or sooner, to make way for newer ones) |
| `slowloris` | requests whose headers never end | closed after 10 s |
| `conn-flood` | 300 idle TCP connections | 32 per address (64 once they show a token) |
| `resume` | a used session token again, two comebacks with one token at once, media with a used token, the invite token as a session token | each works once, for one connection |
| `privilege` | a guest sending each of the host's commands (kick, new invite, control, folders…) | all refused, the invite link still works |
| `values` | positions, speeds, ids and lengths at the ends of their types | refused or bounded; everyone stays, newcomers get in |
| `titles` | a 5000-character title with a line break and invisible characters, 50 ever longer lengths, a title for a library file | one plain line of 200 characters, one change reaches the others, a file's title reaches no one |
| `seek-storm` | a guest seeking, pausing and playing as fast as it can | the others' players are moved a few times, not once per command |
| `big-playlist` | a playlist of the longest links up to its size limit, moved again and again, while one participant stops reading | refused past 1 MiB, moves limited, the non-reader let go |
| `delays` | a guest whose player stalls again and again; then the room is told not to wait for them | the room waits, then goes on and is not held up again |
| `old-run` | reports and commands about an earlier start of the item, or one that never was | they change nothing |
| `report-flood` | a guest's player reporting something new as fast as the connection may | the others get the room at most four times a second |
| `frames` | WebSocket frames written by hand: 4 EiB long, 1.25 MiB in fragments, 2000 pings, unmasked, reserved bits and opcodes, broken UTF-8; and a message in one-byte fragments | each closes its connection; the fragmented message is answered |
| `hub-stall` | eight tasks sending Hellos with wrong tokens while a member's chat is timed | the chat keeps its pace |
| `crowd` | 600 idle connections from 30 addresses (127.0.0.x, so only against a server on the same machine) | the member stays, someone with the link gets in |

`media` adds a file of the server's library to the playlist (it needs one shared folder with
a video). `lag` and `never-there` leave *Room waits* on. They, `fake-stall`, `ghosts`,
`values`, `titles`, `seek-storm`, `amplify`, `big-playlist`, `delays`, `old-run` and
`report-flood` add links of their own and take them out again; `titles` also uses a
library file when there is one. The server keeps the place of a participant it cut off
for a while; after each attack, `all` comes back with every session the attack opened
and leaves, so that the next one finds the room empty.

One attack is not in `all`, as **the invite link does not work afterwards**:

```sh
sppy-attack new-link 'sppys://host:8740/<invite>#<pin>' --host-link 'sppys://host:8740/<host>#<pin>'
```

The host changes the invite link 60 times at once: only the newest one lets anyone in, only the
host is told it, those in the room stay, and the changes are limited.

## Against the app

```sh
sppy-attack fake-server --listen 127.0.0.1:18799
```

Join the `sppys://127.0.0.1:18799/any-token#<pin>` link it prints (it makes a certificate
of its own at every start) from the app. The fake server answers with a
welcome full of tricky values, then sends links the player could read differently, paths
up, a 1 MB chat line, lines that pass for two people, unknown and broken messages, a
library that never comes, positions past 2^63 ms; then it answers pings with a
clock past 2^63 ms. The app should not crash or hang, should ask before
opening any of the links and refuse the ones that are not plain http(s).
