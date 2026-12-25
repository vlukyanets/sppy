--[[
sppy control interface for VLC 3 (https://github.com/vlukyanets/sppy).

sppy copies this file into VLC's Lua interface folder and starts VLC with
  --extraintf=luaintf --lua-intf=sppy --lua-config=sppy={port='…'}
and a secret in the environment variable SPPY_VLC_SECRET. The module connects to sppy on
127.0.0.1, says hello with the secret and then answers one line per command. VLC's Lua
cannot wait with a timeout, so it never speaks first: sppy asks for the status many times
a second.

Every number on the wire is an integer (time in microseconds, rate in millionths):
VLC applies the system locale, under which Lua reads and prints fractions with a comma.
]]

local VERSION = "5"

-- Set on an input whose item is no longer the one loaded. VLC may take seconds to close it
-- (a decoder waiting for the graphics driver), and shows it as ended meanwhile.
local LEFT = "sppy-left"

local function int(x)
  return math.floor((x or 0) + 0.5)
end

local function fields(line)
  local out = {}
  local start = 1
  while true do
    local tab = string.find(line, "\t", start, true)
    if not tab then
      table.insert(out, string.sub(line, start))
      return out
    end
    table.insert(out, string.sub(line, start, tab - 1))
    start = tab + 1
  end
end

-- What was loaded last: { node, follow, depth, refused }. `node` is the playlist id of
-- what is being played: the item loaded, or what it led to.
local loaded = nil

-- What `node` lists, nested lists included: the entries VLC found in it.
local function listed(node)
  local out = {}
  local function walk(n)
    for _, child in ipairs(n.children or {}) do
      if child.children then walk(child) else table.insert(out, child) end
    end
  end
  walk(node)
  return out
end

-- The id of the item just added to the cleared playlist.
local function added_id()
  local root = vlc.playlist.get("normal", false)
  local first = root and root.children and root.children[1]
  return first and first.id
end

-- VLC runs with --no-playlist-autostart: when the item turns out to be a playlist (a
-- playlist file, or a page VLC's own scripts read), what it lists is not opened by
-- itself. A link's entries are played if they are web addresses; nothing else is opened,
-- since the server or a site would decide what VLC opens: files on this computer,
-- network shares, capture devices. Returns true when the item was refused.
--
-- An item is one video: of what it lists, the first entry is played and the others are
-- taken out, or VLC would go on to them after it. VLC puts what an item lists in its
-- place, so the item is gone then, and the playlist holds its entries.
local function follow_entries()
  if not loaded or loaded.refused or not loaded.node then return false end
  local node = vlc.playlist.get(loaded.node, false)
  local entries = listed(node or vlc.playlist.get("normal", false) or {})
  local next_entry = entries[1]
  if not next_entry then return false end
  for i = 2, #entries do vlc.playlist.delete(entries[i].id) end
  local web = string.match(string.lower(next_entry.path or ""), "^https?://") ~= nil
  if loaded.follow and web and loaded.depth < 3 then
    loaded.depth = loaded.depth + 1
    loaded.node = next_entry.id
    vlc.playlist.gotoitem(next_entry.id)
    return false
  end
  vlc.msg.warn("sppy: not opening what the item lists: " .. tostring(next_entry.path))
  loaded.refused = true
  vlc.playlist.clear()
  return true
end

-- Whether VLC found a video or an audio track in the input.
local function has_tracks(input)
  for _, name in ipairs({ "video-es", "audio-es" }) do
    local ok, values = pcall(vlc.var.get_list, input, name)
    if ok and values and #values > 0 then return true end
  end
  return false
end

local function status()
  local input = vlc.object.input()
  if not input then
    if follow_entries() then
      -- The error state (5): the item cannot be played.
      return "status\t0\t0\t5\t0\t0\t"
    end
    return "status\tnone"
  end
  local item = vlc.input.item()
  local title = item and item:name() or ""
  title = string.gsub(title, "%c", " ")
  local state = int(vlc.var.get(input, "state"))
  -- A playlist (a playlist file, a page VLC's scripts read) is playing or paused for a
  -- moment before VLC reads what it lists, and has no track: it is still opening (1).
  -- A stream (HLS) can be paused before its tracks show: it is still opening too.
  if (state == 2 or state == 3) and not has_tracks(input) then state = 1 end
  -- Says nothing about the item loaded since (6).
  if vlc.var.get(input, LEFT) then state = 6 end
  return "status\t" .. string.format("%d\t%d\t%d\t%d\t%d\t",
    int(vlc.var.get(input, "time")),
    int(vlc.var.get(input, "length")),
    state,
    int(vlc.var.get(input, "rate") * 1000000),
    int(vlc.var.get(input, "cache") * 1000)) .. title
end

local osd_channel = nil

local function run(f)
  local cmd = f[1]
  local input = vlc.object.input()
  if cmd == "status" then
    return status()
  elseif cmd == "load" then
    -- load <uri> <audio languages> <subtitle languages> <title> <follow 0|1> [<name=value> ...]
    local options = { "start-paused" }
    if f[3] and f[3] ~= "" then table.insert(options, "audio-language=" .. f[3]) end
    if f[4] and f[4] ~= "" then table.insert(options, "sub-language=" .. f[4]) end
    for i = 7, #f do table.insert(options, f[i]) end
    local item = { path = f[2], options = options }
    if f[5] and f[5] ~= "" then item.name = f[5] end
    loaded = { follow = f[6] == "1", depth = 0, refused = false }
    if input then vlc.var.create(input, LEFT, true) end
    vlc.playlist.clear()
    vlc.playlist.add({ item })
    loaded.node = added_id()
  elseif cmd == "sub" then
    if not input then return "error\tnothing is open" end
    vlc.input.add_subtitle_mrl(f[2])
  elseif cmd == "seek" then
    if not input then return "error\tnothing is open" end
    vlc.var.set(input, "time", tonumber(f[2]))
  elseif cmd == "play" then
    if vlc.playlist.status() == "paused" then vlc.playlist.pause() end
  elseif cmd == "pause" then
    if vlc.playlist.status() == "playing" then vlc.playlist.pause() end
  elseif cmd == "rate" then
    if not input then return "error\tnothing is open" end
    vlc.var.set(input, "rate", tonumber(f[2]) / 1000000)
  elseif cmd == "osd" then
    -- Without a video window (nothing open, audio only) there is nowhere to show it.
    if not osd_channel then
      local ok, channel = pcall(vlc.osd.channel_register)
      if ok then osd_channel = channel end
    end
    if osd_channel then
      pcall(vlc.osd.message, f[3] or "", osd_channel, "top-left", tonumber(f[2]))
    end
  elseif cmd == "clear" then
    loaded = nil
    vlc.playlist.clear()
  elseif cmd == "quit" then
    vlc.misc.quit()
  else
    return "error\tunknown command " .. tostring(cmd)
  end
  return "ok"
end

local fd = vlc.net.connect_tcp("127.0.0.1", tonumber(config.port))
if not fd or fd < 0 then
  vlc.msg.err("sppy: cannot connect to sppy on port " .. tostring(config.port))
  vlc.misc.quit()
  return
end
vlc.net.send(fd, "hello\t" .. tostring(os.getenv("SPPY_VLC_SECRET")) .. "\t" .. VERSION .. "\n")

local buffer = ""
while true do
  vlc.net.poll({ [fd] = vlc.net.POLLIN })
  local data = vlc.net.recv(fd, 4096)
  if not data or data == "" then break end
  buffer = buffer .. data
  while true do
    local nl = string.find(buffer, "\n", 1, true)
    if not nl then break end
    local line = string.gsub(string.sub(buffer, 1, nl - 1), "\r$", "")
    buffer = string.sub(buffer, nl + 1)
    local ok, reply = pcall(run, fields(line))
    if not ok then reply = "error\t" .. string.gsub(tostring(reply), "%c", " ") end
    vlc.net.send(fd, reply .. "\n")
  end
end

-- sppy is gone: a player nobody controls would only drift away from the room.
vlc.net.close(fd)
vlc.misc.quit()
