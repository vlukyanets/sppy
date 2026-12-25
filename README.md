# sppy

Synchronized video watching for small groups — a Syncplay alternative written in Rust.

A server keeps the authoritative playback state; every participant runs their own
player (mpv or VLC) that sppy keeps in sync. Media comes from the server's library
(streamed or preloaded into a local cache), from a matching copy on the participant's
own disk, or from any URL the player can open.

Status: early development. Works with mpv and VLC 3 on Linux and Windows; participants
in one room may use different players. Everyone in a room needs a version of sppy with the
same protocol; the app tells you when they differ.

## Install

sppy needs three things on every participant's computer: the sppy app, a video player
that sppy drives (mpv or VLC), and yt-dlp if you want to watch links from YouTube and
other sites.

### 1. The app

**Windows.** From [Releases](https://github.com/vlukyanets/sppy/releases) download
`sppy-…-windows-x86_64.msi` and run it. It installs for your account only, needs no
administrator rights, adds sppy to the Start menu and updates an older install; remove
sppy in *Settings → Apps*. Or take `sppy-…-windows-x86_64.zip` and unpack it anywhere.

sppy is not signed with a code signing certificate, so for a file downloaded with a
browser Windows may show *Windows protected your PC* (SmartScreen) with an unknown
publisher. Click **More info**, check that the file is `sppy-…-windows-x86_64.msi` (or
`sppy.exe`), then **Run anyway**. Windows asks only on the first run of each downloaded
file. To make sure the file is the one from Releases, compare its checksum (below).

**Linux.** On Arch Linux and its derivatives sppy is in the AUR: `paru -S sppy` (or any
other AUR helper). Elsewhere download `sppy-…-linux-x86_64.tar.gz` from
[Releases](https://github.com/vlukyanets/sppy/releases), unpack it and run `sppy`.

The window is drawn with OpenGL on Linux (any Mesa or vendor driver) and with Direct3D 12
or Vulkan on Windows; nothing else is needed for it. The app can host a room by itself:
the server is needed only for an always-on machine (see [Headless server](#headless-server)).

To check a download: `sha256sum -c SHA256SUMS --ignore-missing` (Linux) or
`Get-FileHash <file>` in PowerShell, compared with the line in `SHA256SUMS`.

### 2. A player

sppy does not play video itself: it starts a player and keeps it in sync. Choose one in
⚙ Settings → *Player*. Participants in one room may use different players.

| | Windows | Linux |
|---|---|---|
| [mpv](https://mpv.io) (default) | `winget install mpv` | `mpv` from your distribution |
| [VLC](https://www.videolan.org/vlc/) 3 | the regular installer | `vlc` from your distribution |

sppy looks for `mpv` in `PATH` and for VLC also in `Program Files`. If yours is somewhere
else, enter the full path to `mpv.exe` / `vlc.exe` (or `mpv` / `vlc`) in Settings → *Player*,
right under the player choice. Each player keeps its own path and extra arguments.

### 3. yt-dlp, for links from YouTube and other sites

Files from the library and from your own disk play without it. A link to a page on a
video site (YouTube, Vimeo, Twitch and others) needs [yt-dlp](https://github.com/yt-dlp/yt-dlp),
whichever player you use: it finds the video behind the page.

- **Windows:** `winget install yt-dlp.yt-dlp`, then **restart sppy**: programs started
  before the install do not see it yet. mpv also finds `yt-dlp.exe` put next to `mpv.exe`.
- **Arch Linux:** `sudo pacman -S yt-dlp` (it brings the JavaScript runtime that YouTube
  needs along with it).
- **Other Linux:** yt-dlp from your distribution, if it is recent; otherwise the
  standalone build from its releases page, somewhere in `PATH`.

Video sites change often, and an old yt-dlp stops working with them: keep it updated
(`winget upgrade yt-dlp.yt-dlp`, or your package manager). For YouTube, yt-dlp also needs a
JavaScript runtime; if it says so in its error, install [Deno](https://deno.com)
(`winget install DenoLand.Deno` on Windows).

⚙ Settings → *yt-dlp* has its settings, for either player: the path to yt-dlp if it is not
found by itself, the best quality to pick (*Up to 1080p*, *720p* or *480p* for a slow
connection or computer) and more yt-dlp options in their long form, e.g.
`--cookies-from-browser firefox` for videos that need you signed in. yt-dlp also reads its
own config file (`~/.config/yt-dlp/config`, `%APPDATA%\yt-dlp\config.txt` on Windows).

### 4. Check it

`sppy --version` prints the version (`sppy --help` the options). Run sppy, click
**Become host**, add a YouTube link to the playlist and press **Play**. The player window
opens and the video starts. If not:

- *mpv not found* (or *VLC not found*): install the player, or enter its path in
  ⚙ Settings → *Player*.
- *yt-dlp is not installed or not found*: install it (step 3), or set its path in
  ⚙ Settings → *yt-dlp*.
- *The player could not open the media: yt-dlp: …* on a link: yt-dlp's own reason
  follows; often it is too old (`yt-dlp -U`, or update it with your package manager). Run
  `yt-dlp <the link>` in a terminal to see more.
- *VLC could not open the media in 30 s*: VLC was still opening it (a server that takes
  the connection and never answers). Check that the link or the host's server works.
- The player crashed, or stopped answering for 5 s: sppy closes it, starts it again and
  opens the item where the room is. If that happens again within a minute, the player
  stays closed: **Open player** starts it.

**Updates.** Installed with the Windows installer, sppy updates itself: ⚙ Settings →
*Updates* → **Check now** asks GitHub whether a newer sppy is out; tick *Check for updates
when sppy starts* to have it asked at every start (off by default). Only the app's
version is sent. **Install and restart** downloads the new installer, checks it against
the release's `SHA256SUMS`, closes sppy, installs it and starts the new version. Anywhere
else (the AUR, an unpacked archive, a build from source) sppy does not look for updates:
update it the way you installed it. Update before your friends do (or together): a
different protocol version cannot join. When a server refuses sppy as too old, the app
says so and offers the update right there (**Check for updates**, then **Install and
restart**; elsewhere a link to the release). A server that is older than the app asks
for the host to update it.

### VLC

Like Syncplay, sppy controls VLC through a small Lua interface module: it puts `sppy.lua`
into VLC's Lua folder (`~/.local/share/vlc/lua/intf` on Linux,
`%APPDATA%\vlc\lua\intf` on Windows) and starts VLC with it. The module talks to sppy
over a local connection only. Compared with mpv:

- Web links go through yt-dlp first, as with mpv (video and audio that a site serves
  separately are played together). Without yt-dlp, VLC tries its own scripts, which know
  fewer sites.
- VLC cannot tell how much it has buffered ahead, so a streamed item counts as ready as
  soon as VLC has opened it.
- At the end of an item VLC's window goes black instead of keeping the last frame.

### Build from source

```sh
cargo fetch --locked
cargo build --profile dist -p sppy-app -p sppy-server-cli
```

builds both programs into `target/dist` (`--release` builds faster but bigger). The
fetch comes first: the build collects the license texts of every library offline, from
packages already downloaded.

## Quick start: host from the app

1. Run `sppy`, enter a nickname, open ⚙ Settings → *My media folders* and add a folder.
   Save, then click **Become host**. While you host, your media folders are the library
   everyone picks from, and you play them straight from your disk. Only you choose them,
   in your Settings: nobody can share other folders of your computer from their app.
   Links in them that lead to other places are left out, unless `client.toml` has
   `allow_outside_links = true` under `[host]`.
2. Click **Copy invite link** and send it to your friends (`sppys://host:8740/<token>#<pin>`, encrypted: see [Encryption](#encryption)).
   The list next to it picks the address in the link: one of this computer's
   addresses (LAN, VPN such as Tailscale) or the *Public address* from Settings.
3. Friends paste the link into **Invite link**, enter a nickname and click **Connect**.
   While an address does not answer, **Cancel** gives up.
   With ⚙ Settings → *Invite links* → **Register this app for sppys:// links**
   (Linux, Windows), clicking such a link in a browser or messenger opens sppy with the
   link filled in; if sppy is already open, the link goes to that window. It never joins
   by itself.
4. Add files from **Library** (or a URL) and press **Play**. Pause and seek either in the
   window or directly in the player — everyone follows. Someone clicked the wrong spot?
   For 30 s after a jump, **Back to 12:34** under the transport takes the room back.
5. To remove someone, the host opens ⋯ next to their name in *Participants* → **Remove
   from the room…**. What they were downloading or streaming stops too. They can come back with the invite link they have, unless *Also change the invite link* is
   ticked: then everyone still in the room stays, and newcomers need the new link.
6. **Stop hosting** (top right) leaves the room and stops the server; if others are still
   in the room, the app asks first.

When you leave the room or are removed from it, or the last item is taken off the
playlist, your player pauses where it is; its window stays open. It pauses as well
while the next item is still being downloaded. With *Catching up* set to leave your player
alone it plays on.

When an episode ends the room moves on to the next one by itself. For library files the
server knows their length (read from MKV, WebM, MP4, MOV and AVI headers, or from the
timestamps of MPEG-TS/M2TS files), so this happens
even if nobody has a player open; the next one then waits for someone to open theirs. For links and other formats the room moves on once every
participant's player has reached the end. An item that no player in the room can open is
skipped, and so is a file that is gone. If only files that are gone are left after the end of
an item, the room pauses there. A library file that has begun to play is never skipped: if
every player loses it, the room stays on it, as when everyone closes the player. Choosing a
file that is gone by hand changes nothing.

An item played to its end gets a ✓ (hover over an item to set or clear it by hand). Above
the playlist, **Repeat all** starts again from the first item after the last one (passing over what
cannot be opened, once round at most), **Repeat
one** plays the same item again, and **Shuffle** puts the items after the current one in a
random order. The marks and the repeat mode survive a server restart.

A link someone else added plays right away if it leads to a well-known video site
(YouTube, Vimeo, Twitch, Dailymotion, Rutube, VK Video, Bilibili, SoundCloud). For any
other site the app asks first, since your player would connect to it: **Play** once,
**Always allow** the site (listed in Settings, where ✕ takes it back), or **Skip** and let
the room go on without you. Only plain `http` and `https` links are ever opened: the server
refuses links with spaces, backslashes or a user name in them (`https://youtube.com\@other.site`),
which a player could read as a link to another site than the one asked about.

## Headless server

```sh
sppy-server                       # runs and prints the invite and host links
sppy-server print-tokens          # prints the links without running the server
```

```toml
# ~/.config/sppy/server.toml
listen = "0.0.0.0:8740"
public_address = "mybox.tailnet.ts.net:8740"   # optional, for invite links
max_participants = 8
resume_grace_secs = 60
stall_hold_secs = 10        # 0 = never pause the room for a buffering participant
resume_buffer_secs = 10
motd = "Movie night on Fridays at 9"   # optional, shown in the chat of everyone who joins

# The host can add and remove folders from the app (Settings → Server folders);
# they are saved into this file. Folders can be added only inside media_root, and
# none without it. Set allow_remote_media_changes to false to allow changes only here.
# media_root = "/srv/media"
# allow_remote_media_changes = true

# Symbolic links that lead out of the shared folders are left out (the log names them);
# this shares what they lead to as well.
# allow_outside_links = true

[[media]]
name = "Movies"
path = "/srv/media/movies"
```

The config is optional: without it the server listens on port 8740 with the defaults
above. [server.toml.example](examples/server.toml.example) lists every setting with its default and
what it does. The first start creates the tokens; every start prints the links to join.

Invite link: `sppys://mybox.tailnet.ts.net:8740/<invite token>#<pin>`, encrypted with the
server's own certificate (see [Encryption](#encryption)). Connecting with the host link
instead (the host token in place of the invite token) makes you the host: you control the
room and manage the shared folders in ⚙ Settings → *Server folders*. Keep that link private. Other commands: `rotate-invite`, `rotate-host-token`,
`rotate-cert` (see [Encryption](#encryption)).
State (tokens, the certificate, playlist, position) lives in `~/.local/share/sppy/server/`.

### On Windows

From [Releases](https://github.com/vlukyanets/sppy/releases) download
`sppy-server-…-windows-x86_64.msi` and run it. Like the app's installer it installs for
your account only and needs no administrator rights. It puts `sppy-server` on your PATH
(open a new terminal to use it) and adds *sppy server* to the Start menu, which runs the
server in a console that stays open, so the links and any error can be read. It does not
start the server with Windows. A newer MSI updates the install; remove it in *Settings →
Apps*. The config is `%APPDATA%\sppy\config\server.toml`, the state is in
`%APPDATA%\sppy\data\server`.

### Several rooms

One server can hold several rooms, each with its own links, people, playlist and position;
all of them share the media folders. The first one is the main room; add others with:

```sh
sppy-server room add movies       # prints the room's invite and host links
sppy-server room list             # every other room with its links
sppy-server room remove movies    # its links stop working, its playlist is gone
sppy-server print-tokens --room movies   # also rotate-invite / rotate-host-token --room
```

A running server takes these commands up at once: it opens a new room as soon as someone
uses its link, closes a removed one (everyone in it is disconnected), and after
`rotate-invite` or `rotate-host-token` the new link works and the old one no longer lets
anyone in (those already in the room stay). Only `rotate-cert` needs a restart. The host of a room controls that room; only the main room's
host link changes the server's media folders (⚙ Settings → *Server folders*). A room whose
files cannot be read is named in the log and in `room list`; the others open without it. The app
shows the room's name at the top. *Become host* in the app always has one room.

Built-in limits keep one participant from spoiling the room for the others:

- the playlist holds up to 1000 items, and up to 1 MiB of links and titles (a thousand
  ordinary links fit; a thousand of the longest allowed do not);
- a participant's player can lengthen an item once (the room takes the longest length
  reported);
- the title and length of a link are taken only from the players of those who may control
  the room: until one of them has opened it, the link shows as its address;
- chat allows a burst of 10 messages, then one a second;
- playlist changes, *Don't wait*, new invite links and folder changes allow a burst of 20, then about three a second ("Too
  many changes at once"); so do the reports a player makes of itself and Ready, of which
  the last one always counts, only a little later;
- play, pause, seek, speed changes and *Start without them* allow a burst of 10, then five a second, since each
  one moves every player in the room (a seek key held down in the player sends the room
  its latest position four times a second);
- a participant may come back after a lost connection 10 times at once, then every two
  seconds, and 20 guests may join a room at once, then one a second (the app tries again
  by itself): each gets the playlist and the library whole;
- texts players report (a failure, a link's title) are cut to 200 characters;
- a nickname or a chat message is one line without invisible characters, so that nobody
  can pass for someone else;
- a connection that floods the server with messages or stops reading is dropped;
- a client that sends what the server cannot read is disconnected (and logged), and after
  three times in a minute loses its place in the room;
- connections that have not shown a token yet (a TLS handshake, a WebSocket before it
  joins, a request for media without a valid token) may be 128 at once, 32 from one
  address (fewer if `max_connections_per_ip` is lower, any number with 0); when there
  are 128, the oldest of them is closed to let a new one in, so strangers from many
  addresses cannot keep out someone with a link;
- once a connection has shown a token it is counted apart: one address may have 64 such
  connections (`max_connections_per_ip`), the server 512 in all; one past those limits
  still works, but counts as one that has not shown a token and may be closed like one;
  a request's headers must arrive within 10 seconds;
- an IPv6 address counts as its /64 for every per-address limit.

The app does not trust the server's files either: it follows no redirects of theirs and
refuses a playlist or other text in place of a video, so a host cannot have your player
connect to somewhere else.

### As a service (systemd)

[contrib/systemd](contrib/systemd) has a unit that runs the server at boot as user
`sppy`, with its config and state in `/var/lib/sppy-server`:

```sh
sudo install -Dm644 contrib/systemd/sppy-server.sysusers /etc/sysusers.d/sppy-server.conf
sudo install -Dm644 contrib/systemd/sppy-server.service /etc/systemd/system/sppy-server.service
sudo systemd-sysusers
sudo systemctl enable --now sppy-server
journalctl -u sppy-server -b       # the invite and host links
```

The unit expects the server at `/usr/bin/sppy-server`; change `ExecStart` if it is
elsewhere. The config is `/var/lib/sppy-server/server.toml` (start from
[server.toml.example](examples/server.toml.example), then `sudo systemctl restart sppy-server`). The
user `sppy` must be able to read the media folders: `/srv/media` with the usual
permissions works, a home folder usually needs `setfacl -R -m u:sppy:rX <folder>`.
Commands such as `room add` run as that user, with the same paths:

```sh
sudo -u sppy sppy-server --config /var/lib/sppy-server/server.toml \
  --data-dir /var/lib/sppy-server/data room add movies
```

### In Docker

```sh
mkdir sppy                                    # server.toml and data/ go here
docker run -d --name sppy --restart unless-stopped --user "$(id -u):$(id -g)" \
  -p 8740:8740 -v ./sppy:/sppy -v /srv/media:/media:ro ghcr.io/vlukyanets/sppy-server:0.5
docker logs sppy                              # the invite and host links
```

The image is published with every release: `:0.5.0` for an exact version, `:0.5` for the
latest 0.5.x, `:latest` for the latest release. To build it yourself instead:
`docker build -f sppy-server.Dockerfile -t sppy-server .` and run `sppy-server` in place
of the `ghcr.io/…` name.

The server in the image runs as user 10001, which cannot write to a folder of yours:
`--user "$(id -u):$(id -g)"` runs it as you, so it writes `./sppy` and reads your media.
Rootless Podman maps users differently: there use `--userns=keep-id` instead of `--user`
(with the same `--user`, Podman's user would not be you on the host and could not write
`./sppy`). With SELinux (Fedora and the like), add `:Z` to the `./sppy` volume and `:ro,z`
to the media.

Inside the container the config is `/sppy/server.toml` and the state is `/sppy/data/`.
Media folders are listed by their path inside the container (`path = "/media/movies"`,
`media_root = "/media"`). The container does not know the address others reach it at:
set `public_address` in `server.toml` (then `docker restart sppy`), or the printed links
carry the container's own address. `docker stop` stops the server cleanly; the playlist
and position stay in `/sppy/data/`. Without `--user`, the server runs as user 10001, which
suits a named volume (`-v sppy:/sppy`).

## Encryption

Invite links are encrypted: `sppys://host:8740/<token>#<pin>`. The server (the
app's own while hosting, or `sppy-server`) makes a certificate of its own on the first
start and keeps it with its tokens; the part after `#` pins it. The app checks the
server's certificate against the link, so no domain, certificate authority or proxy is
needed, and nobody between you and the server can read the token, the chat or the video,
or pass for the server. A link pinning another certificate does not connect: the app
says so. The player gets the video from the app (over `127.0.0.1`), which fetches it over
the encrypted connection. The addresses the player sees carry no token: the app adds it to
its own requests, so player titles, histories and logs, and a proxy's access log, never
show it.

If the server's key may have leaked (its data folder was copied, say), `sppy-server
rotate-cert` makes a new certificate and prints the new links; restart the server, then
hand them out: links with the old pin no longer connect. The tokens stay the same.

Every connection is encrypted: the servers take nothing else, and the app opens only
`sppys://` links. The plain `sppy://` links of sppy before 0.7.0 no longer work: ask the
host for a new link.

### Behind a TLS proxy

A proxy with a real certificate (a domain of your own) works too: links then look like
`sppys://watch.example.org:443/<token>`, checked the usual way, without a pin.

With [Caddy](https://caddyserver.com), which gets the certificate by itself:

```
watch.example.org {
    reverse_proxy https://127.0.0.1:8740 {
        transport http {
            tls_insecure_skip_verify
        }
    }
}
```

With nginx (WebSocket upgrade, and no buffering for video):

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

The proxy reaches the server over TLS as well. It does not check the server's own
certificate (`tls_insecure_skip_verify`; nginx does not check by default), which is safe
while both are on the same machine. In `server.toml` listen only locally, so that nobody
bypasses the proxy, and put the
`sppys://` address into the invite links (with the scheme written out, they carry no pin):

```toml
listen = "127.0.0.1:8740"
public_address = "sppys://watch.example.org:443"
max_connections_per_ip = 0   # everyone comes from the proxy's address
```

Links then look like `sppys://watch.example.org:443/<token>`. The port has to be written
out: without one, sppy uses 8740.

## Keeping in sync

The server keeps the room's position; each player follows it. Drifts under 100 ms are left
alone while the room plays. When it pauses, everyone's picture is brought to the frame the
pause was made on: a player more than 40 ms away jumps there once (*Pause band*).
⚙ Settings → *Catching up* picks how your player gets back when it drifts further:

- **Speed up or slow down** (default) — a few percent faster or slower until it is back
  (the pitch stays); a jump only when it is more than 1.5 s off.
- **Jump** — no change of tempo; the player jumps to the room once it is half a second off
  (`jump_threshold_ms` in `client.toml`). Players that cannot change speed
  always do this.
- **Leave my player alone** — sppy opens the items but does not play, pause or move your
  player, and what you do in it does not reach the room.

Of the thresholds only *Dead band* is in ⚙ Settings → *Sync*; the others are set in
`client.toml` (`[advanced]`). Values there that are out of
their limits or contradict each other are set back to their defaults on start, and the app
says which. Settings it does not know (a typo, a name from an older version) are ignored and
named in the log: `unknown setting player.path ignored`. If the file cannot be read at all
(one value of the wrong kind is enough), sppy says so, starts with the default settings and
keeps your file as `client.toml.bad` beside it. Every setting, with its default
and what it does, is in [client.toml.example](examples/client.toml.example).

**Reset to defaults** at the bottom of ⚙ Settings puts the player, yt-dlp, sync, downloads
and the hosting address back the way they were after installing, and saves. Your name, saved
servers, media folders, trusted sites and invite addresses stay.

**My offset** (⚙ Settings → *Sync*) keeps your player that far ahead of the room, or
behind it when negative; nobody else is shifted, and what you do in your player reaches
the room without it, so pausing or seeking still takes everyone to the same moment. If
your copy's intro is 5 s shorter than everyone else's, `-5000` lines up the rest of the
episode; your player then waits at the start of each item until the room is 5 s in. If
your screen shows picture and sound late, e.g. a TV with its own delay, a few hundred ms
ahead puts you level with the others.

**Bluetooth headphones.** Sound reaches Bluetooth headphones about a quarter of a second
late, and the player holds the picture back by as much so that the two match. After every
start and every jump your player is then about 250 ms behind the room, shows a drift of
−250 ms or so next to your name and spends the next 10–15 seconds catching up. To let it
be, raise *Dead band* in ⚙ Settings → *Sync* to 300–400 ms: you stay
about a quarter of a second behind the others, which is hard to notice, and the player
no longer changes speed at the start of each item. *Dead band* goes up to 5000 ms; past
the jump threshold (500 ms) or the seek threshold (1500 ms), the player jumps only once it
is further off than the dead band. An offset does not help here: once the player has caught
up, picture and sound are already level with the room.

The host decides what the room does when someone's player falls behind while it plays
(*Room* → *If someone lags*, under the participants). Joining late is not lagging: whoever
joins jumps straight to where the room is.

- **They catch up** (default) — the room plays on; the one behind speeds up a little or
  jumps ahead.
- **Room waits** — when someone falls more than a second behind, the room goes back
  to them and the others slow down or jump back, as in Syncplay. It goes back by at most
  5 s at a time and at most every 5 s, and not for someone a minute or more behind
  (that player jumps), so that nobody can rewind the room at will by claiming a lag. Someone buffering does not
  pull the room back; after `stall_hold_secs` the room pauses for them as usual.

A new item starts as soon as everyone has loaded it. With *Start* **on Ready** (host, under
*Room*) it also waits until everyone has ticked **I'm ready** in the yellow waiting line;
the players say "Press Ready in sppy" and the participant list shows who is ready (the
green *loaded* next to a name only means that the player has opened the file). Alone in the
room there is nobody to wait for: the item starts once it has loaded. Whoever joins or
comes back while an item waits to start is waited for too; someone whose player is closed
or cannot start is not. With nobody left who has a player open, the item waits for the first
to open one: nothing starts in front of nobody. Ready is only about the start: once the item plays, pausing and
resuming wait for nobody.

The room waits as long as it takes: sppy sets no deadline and removes nobody by itself.
Whoever controls the room decides when it has waited enough, in the yellow waiting line:

- **Start without them** — go on now; the next time the room waits for everyone again.
- **Don't wait for …** — go on without this person from now on. They stay, watch, chat and
  catch up by themselves, but no start, buffering or end of an item waits for them. The list
  says *not waited for* next to their name; tick *The room waits for them* in the **⋯** menu
  there to take it back. It lasts through a lost connection; whoever leaves and joins again
  is waited for again. The host is always waited for.

When someone has held the room up three times during an item, sppy asks those in control
whether to go on without them. It counts a pause for their buffering, going back for them
(*Room waits*) and a start that waited for them alone longer than `stall_hold_secs`.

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
    Playing --> Waiting: someone buffers too long
    Playing --> Waiting: item ended or another chosen
    Paused --> Waiting: item ended or another chosen
```

- When the current item is removed and none comes after it, the room is `Empty` again,
  whatever it was doing.
- The room waits only for those who are connected, have a player open that can show the item,
  and are not marked *not waited for*. A wait is over when each of them is ready, or when
  someone in control presses **Start without them**. While nobody watches, only the latter
  ends it.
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
    Opening --> Preparing: another item or my own file
    Following --> Preparing: another item or my own file
    Following --> Unable: the player lost it
    Unable --> Preparing: another item, my own file or connected again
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

- **Stream** — the player plays the file from the server over HTTP (Range requests).
- **Preload** — the file is downloaded into the cache first (resumable; the next playlist
  item is fetched in advance). After repeated download failures sppy falls back to streaming.
- **My media folders** — if a file with the same fingerprint is found there (any name,
  any folder), it is played directly. A file can also be chosen by hand (*My file…* when
  pointing at a playlist item).

While you host, the switch is hidden: the library is your own folders, so its files always
play from your disk.

Downloads go to the cache: `~/.cache/sppy/media` on Linux,
`%LOCALAPPDATA%\sppy\cache\media` on Windows (`$SPPY_HOME/.cache/media` when `SPPY_HOME`
is set). Its size limit and **Clear cache** are in Settings.

## Subtitles

External subtitles (srt, ass, ssa, vtt, VobSub idx+sub, …) are found next to a video or in a
`Subs/`, `Subtitles/` or `Sub/` folder beside it, including `Subs/<video name>/*.srt`.
Names are compared ignoring case and punctuation: `Movie (2019) [EN].srt` belongs to
`Movie.2019.mkv` with the label `en`, and to a copy `Movie.2019.mp4` beside it. The player shows the subtitle matching the first of
your *Subtitle languages* (Settings), otherwise an unlabeled one; the others are available
as tracks (`j` in mpv, `v` in VLC). Without such a file, the same languages pick a subtitle track inside
the video (MKV, MP4); `en` and `eng` both work. *Audio languages* likewise pick the audio
track (e.g. `ja` for the original of a dubbed series). Changes apply from the next item.

## Privacy

sppy collects no data about you and sends nothing to any networked system unless you ask
it to: it connects to the server or room you host or join, the players and yt-dlp it
starts fetch the links you add, and an install made by the Windows installer asks GitHub
whether a newer version is out only when you press **Check now** or turn on the check at
start (off by default; only the app's version is sent).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

sppy and sppy-server contain libraries under their own licenses (mostly MIT and Apache 2.0),
and carry their license texts inside: ⚙ Settings → *About* → **Third-party licenses** in
the app (the libraries with a filter, the license files of each), and `sppy show-licenses`
or `sppy-server show-licenses` in a terminal (through `$PAGER`, else `less`).
