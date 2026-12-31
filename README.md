# sppy

Watch videos together, in sync: a Syncplay alternative for small groups, written in Rust.

A server keeps the playback state; everyone runs their own player (mpv or VLC), which sppy
keeps in sync. Videos come from the server's library, from a matching copy on your own disk,
or from any link the player can open.

Status: early development. Works on Linux and Windows. Participants in one room may use
different players, but need versions of sppy with the same protocol; the app says when they
differ.

- [Install](#install)
- [Host from the app](#quick-start-host-from-the-app)
- [Headless server](#headless-server)
- [Encryption](#encryption)
- [Keeping in sync](#keeping-in-sync)
- [How it works](#how-it-works)
- [Delivery modes](#delivery-modes), [subtitles](#subtitles), [privacy](#privacy), [license](#license)

## Install

You need sppy, a player (mpv or VLC), and yt-dlp for links to video sites.

### 1. The app

**Windows.** Run `sppy-…-windows-x86_64.msi` from
[Releases](https://github.com/vlukyanets/sppy/releases). It installs for your account only,
without administrator rights, and updates an older install. Or unpack
`sppy-…-windows-x86_64.zip` anywhere. sppy is not code-signed, so Windows may show *Windows
protected your PC*: click **More info**, check the file name, then **Run anyway**.

**Linux.** On Arch Linux: `paru -S sppy` (AUR). Elsewhere unpack
`sppy-…-linux-x86_64.tar.gz` from [Releases](https://github.com/vlukyanets/sppy/releases)
and run `sppy`.

To check a download: `sha256sum -c SHA256SUMS --ignore-missing`, or `Get-FileHash <file>` in
PowerShell compared with the line in `SHA256SUMS`.

### 2. A player

| | Windows | Linux |
|---|---|---|
| [mpv](https://mpv.io) (default) | `winget install mpv` | `mpv` from your distribution |
| [VLC](https://www.videolan.org/vlc/) 3 | the regular installer | `vlc` from your distribution |

Choose one in ⚙ Settings → *Player*. If sppy does not find it, enter its full path there.

### 3. yt-dlp, for links to video sites

Links to pages of YouTube, Vimeo, Twitch and others need
[yt-dlp](https://github.com/yt-dlp/yt-dlp), with either player; files play without it.

- **Windows:** `winget install yt-dlp.yt-dlp`, then restart sppy.
- **Arch Linux:** `sudo pacman -S yt-dlp`.
- **Other Linux:** your distribution's package if it is recent, else the standalone build
  from its releases page, in `PATH`.

Keep it updated: sites change often. For YouTube it also needs a JavaScript runtime such as
[Deno](https://deno.com) (`winget install DenoLand.Deno`; on Arch it comes with the package).
⚙ Settings → *yt-dlp* has its path, the best quality to pick and more options, e.g.
`--cookies-from-browser firefox` for videos that need you signed in.

### If a video does not open

- *mpv / VLC / yt-dlp not found*: install it, or set its path in ⚙ Settings.
- *The player could not open the media: yt-dlp: …*: yt-dlp's own reason follows; most often
  it is too old. `yt-dlp <the link>` in a terminal shows more.
- *Your player could not open this video*: **Try again** opens it once more, only for you.
- *VLC could not open the media in 30 s*: the link's or the host's server does not answer.
- The player crashed or stopped answering: sppy starts it again. If that happens twice within
  a minute it stays closed until you click **Open player**.

### Updates

Only an install made by the Windows installer updates itself: ⚙ Settings → *Updates* →
**Check now**, then **Install and restart** (the download is checked against `SHA256SUMS`).
*Check for updates when sppy starts* is off by default. Everything else is updated the way it
was installed. Update together with your friends: different protocol versions cannot join.

### VLC compared with mpv

sppy controls VLC through a small module, `sppy.lua`, which it puts into VLC's Lua folder
(`~/.local/share/vlc/lua/intf`, `%APPDATA%\vlc\lua\intf` on Windows). VLC cannot tell how much
it has buffered, so a streamed item counts as ready once it is open, and at the end of an
item its window goes black instead of keeping the last frame.

### Build from source

```sh
cargo fetch --locked       # the build collects the libraries' licenses offline
cargo build --profile dist -p sppy-app -p sppy-server-cli   # into target/dist
```

## Quick start: host from the app

1. Enter a nickname, add a folder in ⚙ Settings → *My media folders*, Save, and click
   **Become host**. Your folders are now the library everyone picks from. Only you can
   change them. Links in them that lead elsewhere are left out, unless `client.toml` has
   `allow_outside_links = true` under `[host]`.
2. Pick the address others can reach you at (LAN, a VPN such as Tailscale, or your *Public
   address*) and send them the link from **Copy invite link**.
3. Friends paste it into **Invite link**, enter a nickname and click **Connect** (**Cancel**,
   or **Disconnect** after a few seconds, gives up while the address does not answer). Next
   time the last server is filled in; the others are in **Earlier servers**.
   ⚙ Settings → *Invite links* can make sppy open such links when they are clicked; it never
   joins by itself.
4. Add files from **Library**, or a link, and press **Play**. Drag items of the playlist to put
   them in another order. Pause and seek in the window or in the player: everyone follows. For
   30 s after a jump, **Back to …** undoes it. The speed (0.25× to 4×) is set in the window; a
   click on the number brings **1×** back.
5. To remove someone: ⋯ next to their name → **Remove from the room…**. Tick *Also change the
   invite link*, or they can come back with the one they have.
6. **Stop hosting** leaves the room and stops the server.

**The playlist.** When an item ends, the next one starts. An item nobody can open, or a file
that is gone, is skipped. What comes in place of a skipped or removed item plays only if the
room was playing; otherwise it waits for **Play**. Items played to the end get a ✓.
**Repeat all**, **Repeat one** and **Shuffle** are above the playlist.

**Links.** Those to well-known video sites (YouTube, Vimeo, Twitch and a few others) play right
away, unless something in them may lead elsewhere. For any other link the app asks first, as
your player would connect to that site: **Play**, **Always allow** or **Skip**. It does not
ask about links you added since you started it. Only plain `http` and `https` links are
opened.

**Your player** pauses, and stays open, when you leave or are removed, when the playlist
becomes empty, and while the next item is being downloaded. While the server cannot be reached
it is yours alone: it plays on, and pause and seek work, until the room is back and it follows
again.

## Headless server

For a machine that is always on. In Windows, `sppy-server-…-windows-x86_64.msi` installs it
for your account, on your `PATH` and in the Start menu; it does not start with Windows.

```sh
sppy-server                       # runs and prints the invite and host links
sppy-server print-tokens          # prints the links without running the server
sppy-server rotate-invite         # a new invite link; also rotate-host-token, rotate-cert
```

The **host link** makes whoever opens it the host, who controls the room and the shared
folders: keep it private. Give the **invite link** to everyone else.

The config is optional:

```toml
# ~/.config/sppy/server.toml   (%APPDATA%\sppy\config\server.toml on Windows)
public_address = "mybox.example.org:8740"   # put into the links
# Lets the host add folders inside this one from the app (Settings → Server folders).
media_root = "/srv/media"

[[media]]
name = "Movies"
path = "/srv/media/movies"
```

[server.toml.example](examples/server.toml.example) lists every setting with its default.
Tokens, the certificate, the playlist and the position are kept in
`~/.local/share/sppy/server/` (`%APPDATA%\sppy\data\server` on Windows).

### Several rooms

Each room has its own links, people and playlist; all share the media folders.

```sh
sppy-server room add movies       # prints the room's links
sppy-server room list
sppy-server room remove movies    # its links stop working, its playlist is gone
sppy-server print-tokens --room movies   # also rotate-invite, rotate-host-token
```

A running server takes these up at once; only `rotate-cert` needs a restart. New links do not
disconnect those already in the room. Only the host of the main room, the one without a name,
changes the shared folders. A shared folder that is empty, such as one of a drive not mounted yet,
is looked into every minute. A room whose files cannot be read is named in the log and in
`room list`; the others open without it.

### As a service (systemd)

[contrib/systemd](contrib/systemd) has a unit that runs `/usr/bin/sppy-server` as user `sppy`:

```sh
sudo install -Dm644 contrib/systemd/sppy-server.sysusers /etc/sysusers.d/sppy-server.conf
sudo install -Dm644 contrib/systemd/sppy-server.service /etc/systemd/system/sppy-server.service
sudo systemd-sysusers
sudo systemctl enable --now sppy-server
journalctl -u sppy-server -b       # the invite and host links
```

The config is `/var/lib/sppy-server/server.toml`. The user `sppy` must be able to read the
media folders (for a home folder: `setfacl -R -m u:sppy:rX <folder>`). Other commands run as
that user, with the same paths:

```sh
sudo -u sppy sppy-server --config /var/lib/sppy-server/server.toml \
  --data-dir /var/lib/sppy-server/data room add movies
```

### In Docker

```sh
mkdir sppy                                    # server.toml and data/ go here
docker run -d --name sppy --restart unless-stopped --user "$(id -u):$(id -g)" \
  -p 8740:8740 -v ./sppy:/sppy -v /srv/media:/media:ro ghcr.io/vlukyanets/sppy-server:latest
docker logs sppy                              # the invite and host links
```

- Set `public_address` in `sppy/server.toml`: the container does not know its outside address.
  Media folders are listed by their path inside, e.g. `/media/movies`.
- Tags: `:X.Y.Z`, `:X.Y` and `:latest`. To build it yourself:
  `docker build -f sppy-server.Dockerfile -t sppy-server .`
- Rootless Podman: `--userns=keep-id` instead of `--user`. With SELinux add `:Z` to the
  `./sppy` volume and `:ro,z` to the media.
- Without `--user` it runs as user 10001, which suits a named volume (`-v sppy:/sppy`).

### Limits

Limits keep one participant, or a stranger, from spoiling the room for the others: on the rate
of messages, chat, playlist and playback changes and joins, on the size of the playlist (1000
items, 1 MiB) and on open connections (`max_connections_per_ip`, 64 by default, and 512 in
all). Nicknames and chat cannot have invisible characters, so nobody passes for someone else.
The app does not trust the server either: it follows none of its redirects and refuses a
playlist in place of a video.

## Encryption

Every connection is encrypted. A link is `sppys://host:8740/<token>#<pin>`: the server makes
its own certificate, and the part after `#` pins it. So no domain or certificate authority is
needed, and nobody in between can read the traffic or pass for the server. The player gets the
video from the app over `127.0.0.1`, and never sees the token.

If the server's key may have leaked, run `sppy-server rotate-cert`, restart the server and
hand out the new links. Links that start with `sppy://` (before 0.7.0) no longer work.

### Behind a TLS proxy

A proxy with a real certificate works too. The links then have no pin:
`sppys://watch.example.org:443/<token>` (write the port out: the default is 8740). In
`server.toml`:

```toml
listen = "127.0.0.1:8740"    # only the proxy reaches it
public_address = "sppys://watch.example.org:443"
max_connections_per_ip = 0   # everyone comes from the proxy's address
```

[Caddy](https://caddyserver.com):

```
watch.example.org {
    reverse_proxy https://127.0.0.1:8740 {
        transport http {
            tls_insecure_skip_verify
        }
    }
}
```

nginx:

```nginx
location / {
    proxy_pass https://127.0.0.1:8740;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 1h;
    proxy_buffering off;
}
```

Neither checks the server's own certificate, which is safe while both are on one machine.

## Keeping in sync

The server keeps the room's position and each player follows it. ⚙ Settings → *Catching up*
picks how yours gets back when it is more than 100 ms (*Dead band*) off:

- **Speed up or slow down** (default): by a few percent; it jumps only when more than 1.5 s off.
- **Jump**: no change of tempo; it jumps once half a second off.
- **Leave my player alone**: sppy opens the items but does not play, pause or move your player,
  and what you do in it does not reach the room.

**My offset** (⚙ Settings → *Sync*) keeps your player that many ms ahead of the room, or behind
it when negative: for a copy with a shorter intro (`-5000` for 5 s) or a screen that shows
everything late. Nobody else is affected.

**Bluetooth headphones** put your player about 250 ms behind after every start and jump, and it
spends some seconds catching up. To let it be, raise *Dead band* to 300–400 ms.

Every other setting is in `client.toml`: see
[client.toml.example](examples/client.toml.example). If the file cannot be read, sppy starts
with the defaults and keeps yours as `client.toml.bad`. **Reset to defaults** in ⚙ Settings
keeps your name, servers, media folders, trusted sites and invite addresses.

### When someone falls behind

The host picks in *Room* → *If someone lags*:

- **They catch up** (default): the room plays on.
- **Room waits**: the room pauses for whoever is 1 to 10 s behind, until their player has played
  on to where it stopped. They miss nothing, and nobody sees a part twice. It plays for at least
  5 s between two such stops; whoever falls behind again sooner may have to jump.

*Catching up* in each one's own settings closes what is left: every gap with **They catch up**,
those under a second (or over 10 s, with a jump) with **Room waits**. The room does not wait for a
player on **Leave my player alone**.

Either way, the room pauses for someone who buffers longer than `stall_hold_secs` (10 s).

### When the room waits

A new item starts once everyone has loaded it; with *Start* **on Ready** (host), once everyone
has also ticked **I'm ready**. Those whose player is closed or cannot open the item are not
waited for. There is no deadline, and nobody is removed automatically: whoever controls the
room decides, in the yellow waiting line:

- **Start without them**: go on now; the next time the room waits for everyone again.
- **Don't wait for …**: no longer wait for this person. They stay and catch up by themselves.
  *The room waits for them* in their ⋯ menu takes it back.

After someone has held the room up three times during an item, sppy suggests the latter.

## How it works

What the server says goes. A client asks for things and tells how its own player is doing;
it never changes the room by itself, and nothing it says about others counts.

### Who may do what

```mermaid
flowchart LR
    H([Host]) -->|and all of| C([In control])
    H --> H1[Decide who controls the room]
    H --> H2[Remove someone, change the invite link]
    H --> H3[Share the server's folders]
    H --> H4[Set the ready check and what happens if someone lags]
    C -->|and all of| G([Guest])
    C --> C1[Play, pause, seek, change speed]
    C --> C2[Edit the playlist]
    C --> C3[Start without someone, stop waiting for someone]
    G --> G1[Watch together]
    G --> G2[Chat]
    G --> G3[Press Ready]
```

Every request passes the same gate before anything acts on it:

```mermaid
flowchart LR
    M[Request] --> P{Readable?}
    P -->|no| X[Connection closed]
    P -->|yes| L{Within the limits?}
    L -->|no| D[Refused]
    L -->|yes| R{Has the right?}
    R -->|no| D
    R -->|yes| U{Another item started meanwhile?}
    U -->|yes| D
    U -->|no| V{Values make sense?}
    V -->|no| D
    V -->|yes| S[The room changes]
    S --> A[Everyone is told]
```

A refused client is sent the room as it is and puts its player back. A guest who pauses in
their own player without control does not even get that far: their sppy puts the player back
at once and says why.

### The room

```mermaid
stateDiagram-v2
    [*] --> Empty
    [*] --> Paused: server restarted with a saved item
    Empty --> Waiting: item chosen
    Waiting --> Playing: everyone waited for is ready
    Waiting --> Paused: the same, but paused meanwhile
    Waiting --> Waiting: another item chosen
    Playing --> Paused: pause or last item ended
    Paused --> Playing: play
    Playing --> Waiting: someone buffers too long, or lags with Room waits
    Playing --> Waiting: item ended or another chosen
    Paused --> Waiting: another chosen
```

- When the last participant leaves, or is not back within a minute after losing the connection,
  the room pauses where they left it (an item that ended within that minute stays ended). An
  item that has not started yet waits for the next one to come.
- When the current item is removed and none comes after it, the room is `Empty` again,
  whatever it was doing.
- The room waits only for those who are connected, have a player open that can show the item,
  and are not marked *not waited for*. A wait is over when each of them is ready, or when
  someone in control presses **Start without them**. While nobody watches, only the latter
  ends it.
- An item that someone chose, or that follows one played to its end, plays after its wait.
  One that takes the place of a skipped or removed item does so only if the room was playing.
- Play and pause during a wait decide what comes after it. Seeking and changing the speed
  never change the state.
- Every start of an item has a new number, its *run*. Reports about another run are ignored;
  a pause, play or jump to a position in another run is refused.

### A participant's player

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Preparing: the room has an item and the player is open
    Preparing --> Opening: file or link found
    Opening --> Following: the player opened it
    Preparing --> Unable: link refused or not allowed
    Opening --> Unable: the player could not open it
    Opening --> Preparing: another item, my own file, or a local copy did not open
    Following --> Preparing: another item, my own file, or the local copy broke
    Following --> Unable: the player lost it
    Unable --> Preparing: another item, my own file, Try again or connected again
```

Without an item, or once the player is gone, it is `Idle` again from any state.

*Preparing* covers looking for a local copy, asking about a link, fetching subtitles and
downloading. What the room is told follows from the state, and is sent only when it changes:
*loading* until the player has opened the item and has enough of it, then *ready*,
*stalled* or *ended*; *failed* when unable; *closed* without a player.

### An item starts

```mermaid
sequenceDiagram
    participant G as Guest
    participant S as Server
    participant C as Someone in control
    C->>S: Command: choose an item
    S-->>G: Waiting, run 7
    S-->>C: Waiting, run 7
    C->>S: Report, run 7: ready, length
    G->>S: Report, run 7: ready
    S-->>G: Playing
    S-->>C: Playing
```

### A guest keeps holding the room up

```mermaid
sequenceDiagram
    participant G as Guest
    participant S as Server
    participant C as Someone in control
    loop twice
        G->>S: Report: stalled
        Note over S: longer than stall_hold_secs
        S-->>C: Waiting for the guest
        G->>S: Report: ready
        S-->>C: Playing
    end
    G->>S: Report: stalled
    Note over S: longer than stall_hold_secs
    S-->>C: Waiting for the guest
    S-->>C: The guest keeps delaying the room
    C->>S: Command: don't wait for the guest
    S-->>C: Playing
    G->>S: Report: stalled
    Note over S,C: The room plays on
```

### A connection is lost

```mermaid
sequenceDiagram
    participant G as Guest
    participant S as Server
    G--xS: connection lost
    Note over S: does not wait for the guest, keeps their place for resume_grace_secs (60 s)
    G->>S: Hello with the session token
    S-->>G: Welcome: the whole room and a new token
    G->>S: Report: how my player is doing now
```

## Delivery modes

- **Stream**: the player plays the file from the server.
- **Preload**: the file is downloaded first, and the next item in advance. After repeated
  failures, or when the disk of the cache does not answer, sppy falls back to streaming.
- **My media folders**: a copy of the file found there, whatever its name, is played directly.
  You can also choose one by hand (*My file…* on a playlist item). If your player cannot open the
  copy, the server's file is played.

While you host, everything plays from your disk. Downloads go to `~/.cache/sppy/media`
(`%LOCALAPPDATA%\sppy\cache\media` on Windows); their size limit and **Clear cache** are in
Settings. Over the limit, the files not used for the longest go first; the current item and the
next one always stay.

## Subtitles

Subtitle files (srt, ass, ssa, vtt, VobSub) are found next to a video and in a `Subs/`,
`Subtitles/` or `Sub/` folder beside it, including `Subs/<video name>/`. Case and punctuation do
not matter: `Movie (2019) [EN].srt` belongs to `Movie.2019.mkv`, and to a copy
`Movie.2019.mp4`, with the label `en`.

The player shows the first match of your *Subtitle languages* (Settings), else a file without
a label, else a track inside the video. The others are a key away (`j` in mpv, `v` in VLC).
*Audio languages* pick the audio track the same way.

## Privacy

sppy collects no data about you. It connects to the server you host or join; the player and
yt-dlp fetch the links you add; and GitHub is asked about a newer version only when you ask for
it (see [Updates](#updates)), with nothing but the app's version sent.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

The licenses of the libraries inside are in ⚙ Settings → *About* → **Third-party licenses**, and
in `sppy show-licenses` and `sppy-server show-licenses`.
