-- Load with Wireshark or TShark -X lua_script:tools/studioart.lua.
-- Keep JSON, URLs, serials and NV contents out of the packet summaries.
local proto = Proto("studioart", "Revox STUDIOART")
local f = proto.fields
f.group = ProtoField.uint16("studioart.group", "Control group", base.DEC)
f.cmd = ProtoField.uint8("studioart.cmd", "Command", base.HEX)
f.value = ProtoField.uint8("studioart.value", "Control byte", base.DEC)
f.timer = ProtoField.uint16("studioart.timer", "Standby delay (minutes)", base.DEC)
f.remaining = ProtoField.uint16("studioart.remaining", "Remaining minutes", base.DEC)
f.op = ProtoField.uint16("studioart.op", "LUCI ID", base.HEX)
f.status = ProtoField.uint8("studioart.status", "LUCI status", base.DEC,
    {[0]="Push", [1]="Reply", [2]="Error"})
f.rssi = ProtoField.int16("studioart.rssi", "Wi-Fi signal strength (dBm)", base.DEC)
f.verb = ProtoField.string("studioart.verb", "Command verb")
f.length = ProtoField.uint16("studioart.length", "Payload bytes", base.DEC)

local device = {
    [0x03]="Select source", [0x29]="Volume", [0x2a]="Set volume",
    [0x33]="Wake controller", [0x34]="Get loudness", [0x35]="Loudness",
    [0x36]="Set loudness", [0x37]="Get status", [0x38]="Status",
    [0x3c]="Get playback", [0x3d]="Playback", [0x41]="Get Aux sensitivity",
    [0x42]="Aux sensitivity", [0x43]="Set Aux sensitivity",
    [0x44]="Get automatic updates", [0x45]="Automatic updates",
    [0x47]="Get multi-room mode", [0x48]="Multi-room mode",
    [0x4d]="Power action", [0x4e]="Power reply", [0x54]="Wi-Fi quality", [0x57]="Power-on source",
    [0x58]="Set power-on source", [0x5a]="Auto power on", [0x5b]="Set auto power on",
    [0x61]="L/R swap", [0x62]="Set L/R swap", [0x8d]="Get standby timer",
    [0x8e]="Standby timer", [0x8f]="Set standby timer",
    [0x9a]="Kleernet band", [0x9b]="Set Kleernet band",
    [0x9d]="Disable auto Aux", [0x9e]="Set disable auto Aux",
}
local multi = {
    [0x01]="Pair mode?", [0x03]="Get partners", [0x04]="Partners",
    [0x05]="Unpair", [0x06]="Get B100 gain", [0x07]="B100 gain",
    [0x08]="Set B100 gain", [0x09]="Get B100 crossover", [0x0a]="B100 crossover",
    [0x0b]="Set B100 crossover",
    [0x0c]="Get B100 phase", [0x0d]="B100 phase", [0x0e]="Set B100 phase",
    [0x0f]="Check P100", [0x10]="Get Bass Boost", [0x11]="Bass Boost",
    [0x12]="Set B100 Bass Boost",
    [0x56]="Get Kleernet", [0x57]="Kleernet",
}
-- S100 mcuV3200 uses one byte per setting, separate from the A100's ID-based JSON.
local s100 = {
    [0x2f]="A100 gain", [0x32]="A100 distance", [0x35]="external sub distance",
    [0x38]="B100 distance", [0x3b]="B100 gain", [0x3e]="B100 enable",
}
for reply, name in pairs(s100) do
    multi[reply-1] = "Get S100 " .. name
    multi[reply] = "S100 " .. name
    multi[reply+1] = "Set S100 " .. name
end
local audio_max = {[7]=12, [8]=12, [10]=100, [11]=100, [13]=100, [14]=100, [17]=1, [18]=1}
local events = {
    [0x03]="Subscribe", [0x0a]="Source", [0x2a]="PlayView", [0x2d]="PlayView",
    [0x31]="Position", [0x32]="Source", [0x33]="Play state", [0x40]="Volume",
    [0x46]="Host control", [0x67]="DDMS status", [0x6a]="Channel",
    [0x70]="Mirror", [0x97]="Wi-Fi RSSI", [0xd0]="NV", [0xd1]="Bluetooth", [0xdb]="Zone volume",
    [0xe6]="Sample rate", [0x01ee]="Cast setup notification",
}
local verbs = {
    volume=true, volup=true, voldown=true, play=true, pause=true, source=true,
    maxvolume=true, url=true, loudness=true, bassboost=true, basssboost=true, timerstandby=true,
    power=true, keyvalue=true, SETLEFT=true, SETRIGHT=true, SETSTEREO=true,
}

local function ascii_command(frame, tree)
    local line = frame():string()
    local verb = line:match("^cmd (%a+)")
    verb = verbs[verb] and verb or "unknown"
    tree:add(f.verb, verb)
    local key = line:match("^cmd keyvalue (3[01])\r\n$")
    if key then
        tree:add(f.value, frame(#verb+5,2), tonumber(key))
        return "cmd keyvalue " .. key .. (key == "31" and " (next)" or " (previous)")
    end
    local boost = line:match("^cmd basss?boost ([01]) ?\r\n$")
    if boost then
        tree:add(f.value, frame(#verb+5,1), tonumber(boost))
        return "cmd " .. verb .. "=" .. boost
    end
    return "cmd " .. verb
end

local function control(frame, tree, incoming)
    local group, cmd = frame(2,2):uint(), frame(4,1):uint()
    local name = (group == 2 and device[cmd]) or (group == 3 and multi[cmd])
    if group == 2 and (cmd == 0x3e or cmd == 0x3f) then
        local direction = cmd == 0x3e and "Previous" or "Next"
        if not incoming then
            name = direction .. " track/preset request"
        elseif frame:len() == 5 then
            name = direction .. " key push"
        end
    elseif group == 2 and cmd == 0x32 and not incoming then
        name = "Play radio preset"
    end
    local summary = string.format("G%d 0x%02X %s", group, cmd, name or "Unknown")
    tree:add(f.group, frame(2,2))
    tree:add(f.cmd, frame(4,1))
    tree:add(f.length, frame(0,2), frame:len()-5)
    if frame:len() == 6 then
        tree:add(f.value, frame(5,1))
        local raw = frame(5,1):uint()
        summary = summary .. "=" .. raw
        if group == 3 then
            local reply = s100[cmd] and cmd or (s100[cmd-1] and cmd-1)
            if (reply == 0x32 or reply == 0x35 or reply == 0x38) and raw <= 100 then
                summary = summary .. string.format(" (%g m)", raw / 10)
            elseif (reply == 0x2f or reply == 0x3b) and raw >= 128 then
                summary = summary .. string.format(" (signed %d)", frame(5,1):int())
            end
        end
    elseif group == 3 and audio_max[cmd] and frame:len() > 5 then
        local raw = tonumber(frame(5):string():match('"value"%s*:%s*(%d+)%s*[,}]'))
        if raw and raw <= audio_max[cmd] then
            tree:add(f.value, frame(5), raw)
            summary = summary .. "=" .. raw
            if cmd == 0x07 or cmd == 0x08 then
                summary = summary .. string.format(" (%d dB)", raw - 6)
            elseif cmd == 0x0a or cmd == 0x0b then
                summary = summary .. string.format(" (%d Hz)", math.floor(40 * 1.0162^raw + 0.5))
            elseif cmd == 0x0d or cmd == 0x0e then
                summary = summary .. string.format(" (%g deg)", raw * 1.8)
            end
        end
    elseif group == 0xff and cmd == 0xff and frame:len() > 5 then
        local limit = tonumber(frame(5):string():match('"cmd"%s*:%s*"Volume max get:(%d+) OK'))
        if limit and limit >= 1 and limit <= 100 then
            tree:add(f.value, frame(5), limit)
            return "Max volume limit=" .. limit
        end
        local boost = frame(5):string():match('"cmd"%s*:%s*"BASS_BOOST:([01]) OK')
        if boost then
            tree:add(f.value, frame(5), tonumber(boost))
            summary = "Bass Boost=" .. boost .. " OK"
        end
    elseif group == 2 and cmd == 0x8f and frame:len() == 7 then
        if frame(5,2):uint() == 0xffff then
            tree:add(f.timer, frame(5,2), 0)
            return "G2 0x8F Cancel standby timer"
        end
        tree:add(f.timer, frame(5,2))
        summary = summary .. "=" .. frame(5,2):uint() .. " min"
    elseif group == 2 and cmd == 0x8e and frame:len() > 5 then
        local body = frame(5):string()
        local active = body:match('"timersty"%s*:%s*(%d+)')
        if active == "0" then
            tree:add(f.timer, frame(5), 0)
            summary = summary .. " off"
        elseif active == "1" then
            local delay = tonumber(body:match('"delay"%s*:%s*(%d+)'))
            local remain = tonumber(body:match('"remain"%s*:%s*(%d+)'))
            if delay and remain and delay <= 65535 and remain <= 65535 then
                tree:add(f.timer, frame(5), delay)
                tree:add(f.remaining, frame(5), remain)
                summary = summary .. "=" .. delay .. " min, " .. remain .. " left"
            end
        end
    end
    return summary
end

local function luci(frame, tree, incoming)
    local id = incoming and frame(3,2) or frame(3,1)
    local op = id:uint()
    tree:add(f.op, id)
    if incoming then tree:add(f.status, frame(5,1)) end
    tree:add(f.length, frame(8,2), frame:len()-10)
    local summary = string.format("LUCI 0x%04X %s", op, events[op] or "Unknown")
    if incoming and op == 0x97 and frame(5,1):uint() ~= 2 and frame:len() > 10 then
        local dbm = tonumber(frame(10):string():match("^%-%d%d?%d?$"))
        if dbm and dbm >= -127 and dbm < 0 then
            tree:add(f.rssi, frame(10), dbm)
            return summary .. "=" .. dbm .. " dBm"
        end
    elseif incoming and op == 0x70 and frame:len() >= 14 and frame(10,4):string() == "cmd " then
        return summary .. " " .. ascii_command(frame(10):tvb(), tree)
    elseif incoming and op == 0x70 and frame:len() >= 15 and
            frame(10,2):uint() == frame:len()-12 then
        local inner = frame(10):tvb()
        return summary .. " " .. control(inner, tree:add(proto, frame(10), "Mirrored control"))
    elseif op == 0x6a and frame:len() > 10 then
        local verb = frame(10):string()
        if verbs[verb] then
            tree:add(f.verb, frame(10), verb)
            return summary .. " " .. verb
        end
    end
    return summary
end

function proto.dissector(buf, pinfo, tree)
    local event = pinfo.src_port == 7777 or pinfo.dst_port == 7777
    local incoming = pinfo.src_port == 7777 or pinfo.src_port == 50007
    local offset = 0
    local function more(count)
        pinfo.desegment_offset = offset
        pinfo.desegment_len = count
    end
    while offset < buf:len() do
        local left = buf:len()-offset
        local size, ascii
        if event then
            -- Request an exact byte count only once we know the entire frame size.
            if left < 10 then return more(DESEGMENT_ONE_MORE_SEGMENT) end
            if buf(offset,2):uint() ~= 0 then return offset end
            local length = buf(offset+8,2)
            size = 10 + (incoming and length:uint() or length:le_uint())
        elseif buf(offset,1):uint() == 0x63 and not incoming then
            if left < 4 then return more(DESEGMENT_ONE_MORE_SEGMENT) end
            if buf(offset,4):string() ~= "cmd " then return offset end
            local line = buf(offset):string()
            size = line:find("\r\n", 1, true)
            if not size then return more(DESEGMENT_ONE_MORE_SEGMENT) end
            size = size + 1
            ascii = true
        else
            if left < 2 then return more(DESEGMENT_ONE_MORE_SEGMENT) end
            size = 2 + buf(offset,2):uint()
            if size < 5 then return offset end
        end
        if left < size then return more(size-left) end
        local frame = buf(offset,size):tvb()
        local node = tree:add(proto, buf(offset,size))
        local summary
        if event then
            summary = luci(frame, node, incoming)
        elseif ascii then
            summary = ascii_command(frame, node)
        else
            summary = control(frame, node, incoming)
        end
        node:append_text("  " .. summary)
        if offset == 0 then
            pinfo.cols.protocol = "STUDIOART"
            pinfo.cols.info = incoming and "Speaker: " or "Client: "
        else
            pinfo.cols.info:append(" | ")
        end
        pinfo.cols.info:append(summary)
        offset = offset + size
    end
    return offset
end

local ports = DissectorTable.get("tcp.port")
ports:add(50007, proto)
ports:add(7777, proto)
