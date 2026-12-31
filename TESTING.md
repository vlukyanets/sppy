# Testing sppy

## Automated

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Tests that need mpv (`sppy-player` mpv tests) are skipped when `mpv` is not on `PATH`;
the VLC tests (`sppy-player --test vlc_player`, Unix only) likewise when `vlc` is not, and
their link tests when `yt-dlp` is not (they serve a clip from 127.0.0.1, no internet). They
run VLC headless with its data and config in a temporary folder, so your own VLC settings
and Lua folder are not touched.

UI tests (`egui_kittest`, in `bins/app`) click and type through the accessibility tree and
check what the clicks send; layout tests check widget rectangles (for example that nothing
sticks out of the participants panel at its narrowest). They draw nothing, so they need no
GPU. Flows across the window (the join form, Become host) run the whole app through
`bins/app/src/testing.rs`: no session, server or player behind it, the test reads the
commands it sends.

Sync quality with real players is measured by hand (it depends on the machine's load, so
CI does not run it): two clients with headless mpv must stay within the dead band (100 ms)
of the room.

```sh
cargo test -p sppy-client-core --test real_mpv -- --ignored --nocapture
```

The same for a room with one mpv and one VLC client (Unix): both must stay within 100 ms.
VLC usually sits 40–50 ms behind (its start-up delay, inside the dead band).

```sh
cargo test -p sppy-client-core --test real_vlc -- --ignored --nocapture
```

## Manual: two clients on one machine

1. `cargo run -p sppy-client-core --example two_clients` (optionally pass a media file).
   This starts an embedded server and two clients, each with its own mpv window, and
   prints the drift of both every second.
2. Wait for playback to start in both windows. The printed drift should stay within ±100 ms.
3. Pause in window A → B pauses on the same frame within a second. Unpause in B → both play.
   Pause in window A for 10 s, unpause in window A (not in the app) → both go on from the
   frame they paused on, no jump ahead.
4. Seek in either window (arrow keys, or click the progress bar) → the other follows.
5. Change speed in a window (`[` / `]`) → it snaps back (speed is controlled by the room).
6. Close one mpv window (`q`) → the other keeps playing; the example prints the notice.
7. Kill one mpv process (`kill -9`) → it is restarted once and catches up.
   Freeze one instead (Linux: `kill -STOP <pid>`) and pause in the other window → within
   about 5 s the frozen mpv is closed, a new one opens at the room's position, and the
   room goes on; the client never stops responding meanwhile.
8. Press Ctrl-C → both clients get "The server is shutting down".

## Manual: the app (two instances on one machine)

Run each instance with its own home so they do not share config and cache:
`SPPY_HOME=/tmp/sppy-a cargo run -p sppy-app` and `SPPY_HOME=/tmp/sppy-b cargo run -p sppy-app`.

1. A: Settings → My media folders → add a folder (with a video and a `.srt` next to it), Save,
   **Become host**. Pick an address in the list next to **Copy invite link** (or
   *Other address…* to type one; meanwhile the chat can be typed into), then
   **Copy invite link**.
2. B: paste the link, nickname, Enter (or **Connect**). Both list two participants.
3. A: Library → `+` a file; Playlist shows it; both mpv windows load it; **Play**.
4. Subtitles appear in both players.
5. Reorder (▲▼, or drag a row with the mouse: a line shows where it goes, Esc gives it up;
   without control of the room a row does not move), add a second file, double-click it →
   both switch; remove an item.
   While it plays, remove every item → both players pause, their windows stay open. Add
   the files again and **Play**; B: **Disconnect** → B's player pauses, A's plays on.
   Connect B again.
6. Chat in both directions; messages and notices also appear as OSD in mpv. B leaves and
   joins another room → its chat has nothing of the first one, nor is a message or link B
   had half typed there, or the search in the library. B connects to an address
   that does not answer (`sppys://192.0.2.1:8740/x`) → "Connecting…" with **Cancel**;
   after 10 s "Server unavailable" with **Disconnect**, also while B hosts a room. Restart
   sppy → the form offers the last server B was let into, not this address; with two or more,
   **Earlier servers** above the field has them all, the last one first. Joining with
   the nickname A has → "This nickname is taken, trying again", not "Server unavailable".
   B: add a link to an unknown site (e.g. a direct `.mp4` on some server) → B plays it,
   A sees "B added a link to …" with Play / Always allow / Skip; mpv shows a hint. Skip →
   the room plays on without A. Typing `https://youtube.com\@example.org/v` into the link
   field → a red note and **Add link** is off. Always allow → it plays and the site is listed in
   Settings; ✕ there and Save → asked again next time. A YouTube link plays at once.
   Restart B's app and join again → the link B added is asked about
   on B too.
   Cut B's network and add a link → B: "Your player could not open this video". Network
   back, **Try again** → it plays, and the note is gone.
7. B seeks far ahead in mpv → under A's transport: **Back to <time>** and "B jumped to
   …"; B sees it too. A clicks it → both players return there, and A is offered no undo
   of the undo (B is: "A jumped to …"). After 30 s, on another item, or once
   this one starts again, the line is gone.
   Then A drags the speed at the right of *Now playing* to **1.5×** → once it is let go, both
   players play faster and stay in sync, and B sees the speed too. The same at the ends,
   **0.25×** and **4×**. A click on the number → **1×** again. While the position is dragged,
   its time is shown at the pointer.
8. A: Host → *Only the host*; B pauses in mpv, then seeks → both are taken back at once
   with "Only those who control the room can do that"; A's player does not flinch.
   Switch to *Selected participants*, tick `ctrl` for B → B can pause again.
9. B: switch to **Preload**, select another item → B's player pauses; progress bar in
   Participants
   (point at it: "Downloading: 45%", growing), then playback from the cache. Settings shows
   the cache size; **Clear cache** keeps playlist files. With *Cache limit* at 1 GB and three
   files of about 600 MB, only the current item and the next one stay once another is
   downloaded. Cut B's network during a download for a minute → it goes on where it was, and
   the item plays from the cache.
10. A: while hosting, add a folder in Settings → My media folders (while the system's window
   to pick it is open, sppy's own goes on: the position moves) and Save → it appears
   in B's Library without restarting. Rename that folder (same path) and Save → B's Library
   shows the new name at once, and an item from it already in the playlist still plays.
11. B: Settings → My media folders → add a folder containing a renamed copy of a library
   file, Save → "Video files found" updates and that item plays from the local copy
   (Participants shows `local`). Copy another file there, press **Rescan** → it is found.
   *My file…* on another item, choosing a file that is no video → the server's file plays.
   A (the host) has no Stream/Preload switch: library files play from disk (`local`).
   While A's server runs, A joins a room on another server → the chat says that A's own
   server still runs, and the Stream/Preload switch is there. Joined with that server's host
   link, Settings has *Server folders*.
12. Long stall: throttle B (e.g. `--cache-secs=1` in extra args plus a slow link, or
    `tc qdisc add dev lo root netem rate 1mbit`) → after 10 s everyone waits for B and
    resumes once B has buffered.
13. A: Kick B (with confirmation) → B sees "You were removed from the room" and the join
    form, and B's player is paused. B connects
    again with the same link → back in. Kick B again with *Also change the invite link*
    ticked → B's link is refused ("This invite link is not valid any more"); the new
    link from **Copy invite link** works.
14. Play a library episode, seek close to its end, then close mpv in both windows
    (`q`): when the episode's time is up the playlist moves to the next one by itself.
15. While an item plays, close A's window → B shows "Server unavailable, reconnecting" and
    its player plays on. Pause and seek in B's player → it stays as you left it. In B's window
    the transport, **Add link** and **Shuffle** are off; Enter in the chat keeps the message.
    A: **Become host** again → B is back by itself, its player follows the room, and Enter
    sends the message.
16. A: **Stop hosting** with B in the room → a confirmation; confirm → B shows "Server
    unavailable", A sees the join card with **Become host** again, and port 8740 is free
    (`ss -ltn | grep 8740` prints nothing). Become host again works, also at once. With the
    question still open, B leaves → it closes.
17. Languages: a file with two audio tracks (e.g. `rus` and `jpn`) and an `eng` subtitle track
    inside. Settings → *Audio languages* `ja`, *Subtitle languages* `en`, Save, select the
    file → Japanese audio with English subtitles, without pressing `#` or `j`.
18. Invite links: Settings → *Invite links* → **Register this app for sppys:// links**
    → the card says links open this app. Click an `sppys://` link in a browser: sppy starts
    with the link in the join form (not joined). Click another while sppy is open: no second
    window; the link replaces the one in the form, and while in a room a note says so.
    **Unregister this app for sppys:// links** → clicking links no longer opens sppy.
    (Linux: `xdg-mime query default x-scheme-handler/sppys` prints `sppy-link.desktop` while
    registered.)
    Register, quit, move the program's folder and start it from there → the card says that
    links do not open this app.
19. Look: rows light up under the pointer, the current item has an accent bar, row actions
    (My file…, ▲▼, ✕) appear on hover; transport buttons sit on one line; no squares
    instead of icons anywhere; Settings opens centred with cards. Linux: the same under
   Wayland and X11 (`env -u WAYLAND_DISPLAY sppy`); `RUST_LOG=eframe=debug` says
   "Using the glow renderer". The title bar and taskbar show the sppy icon (a monitor
   with an orange play button); on Windows `sppy.exe` shows it in Explorer as
   well, and `sppy-server.exe` shows the server's icon (a server rack with a play button).
20. Settings: numbers (cache limit, port, dead band) are plain text fields; dragging
    over them changes nothing. `abc` or `5` in *Dead band* → red with the reason, Save is
    off; `6000` → "From 31 to 5000"; `2000` is taken, and a player 1.8 s behind is then
    left alone. Sync shows no other thresholds. Close Settings and open again → the fields
    show the saved values.
21. Quit, put `settle_ms = 600000` under `[advanced]` in client.toml, start again → the
    event log and Settings → Sync say the settle time was set back to the default. Save →
    the note is gone and the file no longer has it.
22. Quit, put `nickname = 5` into client.toml, start again → the window says that the
    file is invalid and kept as `client.toml.bad`; after a join `client.toml` is a new one
    and the copy still has the old settings.

## Manual: catching up

1. Two instances, both playing. In B: ⚙ Settings → *Catching up* → **Jump**, Save. Freeze
   B's player for a second without it noticing (Linux: `kill -STOP <pid>`, then
   `kill -CONT <pid>`) → B jumps back to the room; no speed change appears in mpv's OSD.
   With **Speed up or slow down** the same freeze is closed by a short speed change.
2. B → **Leave my player alone**, Save. A seeks and pauses → B's player does not follow;
   pausing or seeking in B's player does not affect A. B's drift is not shown in the list.
3. B → **Speed up or slow down**, Save → B catches up with the room again.
4. A (host) → *If someone lags* **Room waits**. Freeze B's player for 3 s → within a few seconds
   A's player pauses with "Waiting for B" on its OSD, the waiting line and the list say that B
   is catching up; B plays on for about 3 s, without a jump, then both go on together. A never
   goes back. Freeze it again and press **Start without them** while A stands → A plays on, B
   jumps to it. Back to **They catch up** → the same freeze makes B catch up and A plays on.
5. A (host) ticks *Start* **on Ready** under *Room*, then selects another item. Both players load it and
   show "Now playing: … Press Ready in sppy"; the list shows both as "loaded" and "not
   ready", the waiting line names both as "not ready" and has an **I'm ready** tick. A
   ticks it → A's OSD stays, B's shows "A is ready", the list shows A as ready; B ticks it →
   playback starts. Unticking it before that takes it back.
   With **Start on Ready** unticked, the next item starts as soon as both have loaded it.
6. With **Start on Ready** on, A and B close their players and A selects another item: the
   waiting line says "Waiting for a player to open the item". A opens the player → the line
   names A, and the item starts only after A's player has loaded it and A has ticked
   **I'm ready**.
7. With **Start on Ready** on, B leaves the room; A selects another item → it starts as
   soon as A's player has loaded it: no tick, and the OSD says only "Now playing: …".
8. With **Start on Ready** on and an item playing, the participant list shows no
   "ready" or "not ready" next to anyone and has no *ready* tick. A pauses and resumes →
   it plays on at once.
9. With **Start on Ready** on, A selects another item and does not tick **I'm ready**;
   C joins meanwhile → the waiting line names C too, and the item starts only after C's
   player has loaded it and C has ticked **I'm ready**.
10. B sets the player path to a program that does not exist (Settings → *Player*), leaves
    and joins again → B's row says "player closed"; A selects another item → it starts
    once A's player has loaded it (A ticks **I'm ready** if the check is on), without
    waiting for B.

## Manual: going on without someone

Once with mpv in both windows, once with VLC in B. A is the host, *Start* **on Ready** is on.

1. A selects an item and ticks **I'm ready**, B does not → A's waiting line has **Start
   without them** and **Don't wait for B**; B, in a room with *Only the host*, has neither.
   **Start without them** → it plays; A selects the item again → the room waits for B again.
2. A clicks **Don't wait for B** → it plays at once, the event log says "The room no longer
   waits for B", and *not waited for* stands next to B in both windows. A selects another item
   → it starts when A is ready.
3. Cut B's connection for a few seconds → B comes back still *not waited for*.
4. A: **⋯** next to B → tick *The room waits for them* → the mark is gone, and the next item
   waits for B.
5. *Start on Ready* off. Three times during one item, throttle B until the room waits for B
   and let it go again (see step 12 of *the app*) → the third time A sees "B keeps delaying
   the room. Go on without waiting for them?", B does not. **Keep waiting** closes it for this
   item; on another item the counting starts anew.
6. B leaves and joins again after **Don't wait** → the room waits for B.

## Manual: offset

1. Two instances playing in sync. B: ⚙ Settings → *Sync* → *My offset* `3000`, Save →
   B's player jumps 3 s ahead and stays there; A's does not move, and B shows no drift
   next to B's name.
2. B seeks in B's own player → A lands 3 s before where B landed. B pauses in the player
   → both pause; resuming keeps the 3 s.
3. B's offset `-3000`, then A selects another item → B's player waits at the start for
   about 3 s, then plays 3 s behind A.
4. B types `700000` → "From -600000 to 600000" in red and Save is off. B's offset `0`
   → B is level with A again.

## Manual: playlist

1. Three short items. Play the first to its end → it gets a ✓ and dims; the second starts.
   Hover the first → ○ clears the mark, ✓ sets it again; B sees the same.
2. **Repeat one** → at the end the same item starts again (both players load it anew).
   **Repeat all** on the last item → at its end the first one starts. **No repeat** → after
   the last item the room pauses at its end. Move the file of the last item out of the
   shared folder and rescan the library: with **Repeat all** the one before it is followed by the first, and clicking
   the missing one says that the file is gone while the film plays on.
3. Pause, then remove the current item → the next one loads and stays paused until **Play**.
   After the last item has ended, add another → nothing starts; **Play** goes on with it.
4. **Shuffle** → the items after the current one change order, the same for A and B; the
   current item keeps playing. Restart the server → the order, the marks and the repeat
   mode are still there.

## Manual: Windows installer

The release workflow installs, upgrades and removes both MSIs itself; what it cannot see:

1. Double-click `sppy-…-windows-x86_64.msi` → a progress bar, no administrator prompt.
   **sppy** is in the Start menu with its icon and starts; *Settings → Apps* lists sppy with
   the icon.
2. With sppy running, install a newer MSI → Windows asks to close sppy; afterwards one sppy
   in *Apps*, the newer version in the status line. Settings and the cache are kept.
3. Uninstall from *Apps* → the Start menu entry and `%LOCALAPPDATA%\Programs\sppy` are gone;
   `%APPDATA%\sppy` (settings) stays.
4. Server: double-click `sppy-server-…-windows-x86_64.msi` → no administrator prompt. In a
   new terminal `sppy-server --version` works. Start menu → **sppy server** → a console
   with the links, which stays open after Ctrl-C. Uninstall from *Apps* → the Start menu
   entry is gone and a new terminal no longer finds `sppy-server`.

## Manual: licenses

1. ⚙ Settings → *About* → **Third-party licenses** → a window of its own: the libraries on
   the left (scrolling smoothly through some 450, the filter narrows them), the license
   files of the chosen one on the right. Closing it leaves Settings open; the button
   brings it back. While a video plays in the room, the window still scrolls and follows
   the mouse without lag (`crossbeam-channel`, the longest text), and the main window
   does not slow down while the mouse moves over it.
2. `sppy show-licenses` and `sppy-server show-licenses` in a terminal → `less` (or
   `$PAGER`), `q` returns to the shell; `| head` prints without a pager. The server's
   works with a broken `server.toml` too. On Windows `sppy show-licenses` prints into the
   console without a pager.

## Manual: VLC

Needs VLC 3 with its window (the automated tests only run it headless).

1. ⚙ Settings → *Player* → **VLC**; the framed fields right under the choice turn into
   *VLC path* and VLC's own extra arguments (`vlc` and none at first); back to **mpv**
   shows mpv's again, as they were. Save stays in view below, however far one scrolls.
   **VLC**, **Save** → the mpv window closes and a VLC window opens (no "continue
   playback?" or privacy question). `sppy.lua` is in VLC's Lua folder (README).
2. Two instances as above, A with mpv and B with VLC: add a library file, **Play**. Both
   play; B's drift in the participants list stays small (under ~100 ms) after it settles.
3. In VLC: pause, seek with the slider and the arrow keys, change the speed (`]`) → A
   follows the pause and the seeks, the speed snaps back.
4. Press VLC's **Stop** in the middle → VLC opens the item again where it was and catches up.
5. Seek close to the end of an item → the room moves on to the next item in both players.
6. Messages from sppy appear in VLC's video (top left).
7. Add a YouTube link: VLC shows the video's title (not `videoplayback`), plays picture
   and sound, and stays in sync with mpv. A broken link shows yt-dlp's reason.
8. Windows: with VLC installed by its installer and the path left at `vlc`, sppy finds it;
   adding a link shows no console window.
9. Close VLC's window → the app shows the player as closed, like with mpv.
10. A link to a server that takes the connection and never answers (`nc -l 9999`, add
    `http://127.0.0.1:9999/x.mkv`, **Play**) → after 30 s "VLC could not open the media
    in 30 s", the room is not held up; the next item plays.
11. Without yt-dlp (path set to a missing file), a YouTube link still plays: VLC's own
    script turns the page into the video's web address, which sppy lets it open.
12. Windows: a link to a playlist file listing a network share (serve
    `#EXTM3U` + `file://<other machine>/share/x.mkv`; add it as a link) → "VLC could not
    open the media"; on the other machine no SMB connection arrives (its firewall log, or
    `Get-SmbSession`), not even for VLC's playlist view.

## Manual: updates

Windows, installed from the MSI (an older release, so that a newer one is out):

1. Fresh config → no request to GitHub at start (nothing about updates on screen).
2. Settings → *Updates* → **Check now** → "Checking…", then "sppy … is available" with
   **Install and restart** (or "You have the latest version (…)"). Offline → "Could not
   check: cannot reach GitHub: …".
3. Tick *Check for updates when sppy starts*, **Save**, restart: a banner says "sppy … is
   available (you have …)" with **Install and restart** and **Dismiss**.
4. **Install and restart** → "Downloading the update…", sppy closes, the installer's
   progress bar shows, the new version starts by itself (Settings → *Updates* → **Check
   now** says it is the latest). `%LOCALAPPDATA%\sppy\cache\update` holds the MSI and
   its log.
5. Join a room first, then **Install and restart** → asked first; **Cancel** keeps you in
   the room. Hosting, the question says the room stops for everyone. Not in a room: click,
   and join one during the download → asked then; after **Cancel** the next click installs
   without downloading again.
6. Join a server built from a newer protocol (e.g. a newer `sppy-server`) → "This server
   runs a newer sppy … Update this app to join." with **Check for updates**; click → the
   release with **Install and restart** under it, no banner at the top. The other way round
   (this app newer than the server) → "Ask the host to update sppy on it.", no button.

The portable zip on Windows, and Linux (AUR, archive, build from source): Settings has no
*Updates* card and nothing is asked of GitHub, even with `check_updates = true` in
client.toml. Refused by a newer server, they show a *Get the latest sppy* link instead.

## Manual: reset to defaults

1. Change the player (VLC), its arguments, the yt-dlp quality, *Dead band* and the port;
   add a media folder and a trusted site. **Save**.
2. **Reset to defaults** → a question with **Reset** and **Cancel**; **Cancel** changes
   nothing. **Reset** → mpv is the player again (the mpv window opens), the fields show the
   defaults, `client.toml` keeps only the name, folders, servers, sites and addresses.
3. **Reset to defaults**, then close Settings and open them again → the question is gone.
4. Change *My offset* and add a media folder, close Settings with ✕ → opened again, they
   show the old values. Then switch Stream/Preload and restart sppy: still the old values.

## Manual: yt-dlp settings and arguments

1. ⚙ Settings → *yt-dlp* → *Quality* **Up to 480p**, **Save** → the player restarts. Add
   a YouTube link: the video is 480p (mpv: `i` shows the size), with mpv and with VLC.
2. *Options* `-f best` → the field says to use the long form and **Save** is off.
   `--cookies-from-browser firefox` → Save works; a video that needs a signed-in user plays
   (with Firefox signed in to the site).
3. *yt-dlp path* set to a file that does not exist, **Save**, add a YouTube link → the
   status line and the participant list say "yt-dlp is not installed or not found" (mpv;
   VLC first tries its own scripts and says so only when they fail too). Clearing the
   path → it works again.
4. *Player* → **mpv**, extra arguments `--volum=70`, **Save** → at once the window says that mpv
   closed, and names the argument. `--title="My films"` → mpv starts with that title, and the
   field shows the quotes again the next time. Then pick another player and **Save** while
   mpv is still starting → the other one opens.

## Manual: headless server over Tailscale

1. On the server: create `~/.config/sppy/server.toml` with a `[[media]]` folder, run
   `sppy-server`: it prints the invite and host links, on later starts too.
2. On two other machines, connect with the invite link it printed, with
   `public_address = "<tailscale-name>"` set (`sppys://<tailscale-name>:8740/<invite>#<pin>`).
3. Repeat steps 2–5 above in stream mode, then in preload mode.
4. Connect with the host link instead of the invite link:
   you are the host. **Copy invite link** in the top bar gives a link with the server's
   address, not the host's token, and others join with it. Settings → *Server folders* lists the `[[media]]` folders. Without
   `media_root` in `server.toml` it says to set one and offers no way to add. Set
   `media_root = "/srv/media"` and restart: the hint shows it. Share a folder inside it →
   it appears in everyone's Library and in `server.toml` (comments kept). Remove it
   (✕, confirm) → gone from both. A relative, missing or outside path (`/etc`,
   `/srv/media/..`) shows the reason. With `allow_remote_media_changes = false` the list
   is read-only.
5. In a shared folder: `ln -s /somewhere/else/film.mkv linked.mkv`, then rescan → it is
   not in the Library, and the server's log names the link and `allow_outside_links`. Set
   that to `true` in `server.toml` and restart → it is there and plays. Share an empty
   folder and put a film into it → it is in the Library within about a minute, without a
   rescan.
6. Set `motd = "Hello"` in `server.toml` and restart: everyone who joins sees *Hello* in
   the chat, also with *events* unticked; a dropped connection that comes back does not
   show it again.
7. Connect with `sppy://example.org/x` (a plain link of sppy before 0.7.0) → the app
   says the address is invalid and tries nothing.

## Manual: headless server as a systemd service

1. Install and start it as in README → *As a service*. `journalctl -u sppy-server -b`
   shows the links; joining with them works, and a library folder under `/srv/media`
   plays.
2. `sudo systemctl restart sppy-server` → the same links, the playlist and position are
   back. `sudo -u sppy sppy-server … room add movies` → its link joins at once.
3. `systemd-analyze security sppy-server` rates it OK or better.

## Manual: headless server in Docker

1. Run as in README → *In Docker* (the published image, or one built from this tree), with a folder of videos mounted at `/media`
   and `public_address` set to this machine's address in `sppy/server.toml`.
   `docker logs sppy` shows links to that address.
2. Connect from the app with the host link: Settings → *Server folders* adds
   `/media/<folder>` (with `media_root = "/media"`); its files appear in the Library and
   play.
3. Add a few items, `docker stop sppy` (stops at once, logs "shutting down"),
   `docker start sppy` → the same tokens, the playlist and position are back.
4. With a named volume instead (`-v sppy:/sppy`, no `--user`) the server starts and keeps
   its tokens across `docker rm` / `docker run`.

## Manual: encrypted links

1. A: **Become host** → the invite link is `sppys://<address>:8740/<token>#<pin>`. B joins
   with it from another machine: stream, preload and seeking work
   (the player reads from `127.0.0.1`: `ss -tn` on B shows no connection from the player to
   A). `tcpdump -A port 8740` on the way shows no token, chat or video in clear text.
   In mpv, `i` (stats) and the window title show `http://127.0.0.1:<port>/<key>/media/<id>`:
   no `?t=` and no token in it; the same in VLC's *Media Information* and *Recent media*.
2. Change one character of the pin in the link → B does not connect and says the
   server's certificate does not match the invite link.
3. Restart A's app and host again → the same pin: old links still work.
   With `sppy-server`: `sppy-server rotate-cert` prints links with a new pin; the server
   still answers the old ones until restarted, and after the restart only the new ones
   connect (the old ones say the certificate does not match).
4. `curl -v http://<address>:8740/ws`, `…/library` and `…/media/x` get the
   connection closed with no answer: nothing is served without TLS.
   `public_address = "sppy://<name>"` in `server.toml` → `sppy-server` prints links to
   this machine's address and a note that public_address is not an address.

## Manual: several rooms

1. `sppy-server room add movies` → links for room movies. Start the server: it prints the
   main room's links and then room movies'.
2. A joins with the main invite link, B with movies' → B's window shows "room movies" at
   the top, A's nothing. A playlist change in one room does not show in the other; the
   library is the same in both.
3. B with movies' host link: Settings → *Server folders* offers no way to add (not the
   admin); A with the main host link can add and remove folders, and both rooms see the
   new files.
4. While the server runs: `sppy-server room add late` → its invite link joins at once.
5. Restart the server → both rooms have their playlists and positions back.
6. `sppy-server room remove movies` while the server runs → B is disconnected at once and
   movies' links are refused ("This invite link is not valid any more"). The same with
   `room remove movies && room add movies` in one go; the new links open an empty room.
7. While the server runs: `sppy-server rotate-invite` → the printed link joins, the old
   one is refused; those in the room stay. The same for `rotate-host-token`.
8. Write `host = 1` into `rooms/late/tokens.toml` of the data directory and restart → the
   server runs, names room late as one it cannot open, and the other links work.
9. `kill <pid>` of the server (Linux) → it logs "shutting down" and ends.

## Manual: hostile traffic

CI runs all the server attacks of [tools/sppy-attack](tools/sppy-attack/README.md) against a
server of its own (`tools/sppy-attack/run-local.sh`, also here). By hand:

1. Against `sppy-server` with a shared folder holding a video:
   `sppy-attack all <invite link> --host-link <host link>` → every line OK, exit code 0.
2. `sppy-attack fake-server`, and join it from the app → the app stays responsive, asks
   before opening each link, refuses `file:`, `javascript:` and the `\@` link, shows the
   chat line on one line; Disconnect works.
3. B in the room plays a shared file; from another machine `sppy-attack pending <invite
   link>` several times at once → B's playback and chat go on, and C still joins with the
   link while it runs.

## Manual: behind a TLS proxy

1. Run the server with `listen = "127.0.0.1:8740"` and
   `public_address = "sppys://<domain>:443"` behind Caddy (see README → Encryption).
2. `sppy-server print-tokens` prints `sppys://<domain>:443/…` links.
3. Connect from another machine with that link: streaming,
   preload and seeking work through the proxy.
