#!/usr/bin/env python3
"""Makes src/date/zones.bin, the time zones for systems that have no files of them.

    python3 tools/zones.py ZONEINFO WINDOWS_ZONES src/date/zones.bin

ZONEINFO is a directory with compiled zones, `tzdata.zi` and `zone.tab`, such as
`tzdata/zoneinfo` in the package `tzdata` on PyPI. WINDOWS_ZONES is
`supplemental/windowsZones.json` of the npm package `cldr-core`.

The format, which src/date/builtin.rs reads. Numbers are LEB128 varints, a signed
one is folded (0, -1, 1, -2, ...), a text is its length and its bytes.

    text     version
    n        zones, then for each the length of its data
    text     names, by their lower-case form, each ended by a line feed
    per name the zone, and the name that is the primary one, as numbers
    n        Windows names, then for each: text, the name of the default zone, n,
             and n times two letters for a country and the name of its zone
    data     of the zones, one after the other

And of a zone: n, n times (signed: seconds ahead of UTC, 1 if daylight time, text:
abbreviation), the POSIX rule as text, m, m times when a kind of time begins, then
which kind, two in a byte, the first one low, or one if there are more than 16. The
first beginning is signed seconds, others are from the one before: twice the
minutes, or one more than twice the seconds.
"""
import json
import os
import struct
import sys

# As in src/date/zones.rs.
STAY = {
    "Africa/Asmera": "Africa/Asmara", "Africa/Timbuktu": "Africa/Bamako",
    "America/Coral_Harbour": "America/Atikokan", "America/Virgin": "America/St_Thomas",
    "Antarctica/South_Pole": "Antarctica/McMurdo", "Atlantic/Jan_Mayen": "Arctic/Longyearbyen",
    "Iceland": "Atlantic/Reykjavik", "Pacific/Ponape": "Pacific/Pohnpei",
    "Pacific/Truk": "Pacific/Chuuk", "Pacific/Yap": "Pacific/Chuuk",
}


def varint(n):
    out = bytearray()
    while n > 127:
        out.append(n & 127 | 128)
        n >>= 7
    out.append(n)
    return bytes(out)


def signed(n):
    return varint(n * 2 if n >= 0 else -n * 2 - 1)


def text(s):
    s = s.encode()
    return varint(len(s)) + s


def pack(data):
    def header(at):
        assert data[at:at + 4] == b"TZif" and data[at + 4:at + 5] >= b"2"
        return struct.unpack(">6I", data[at + 20:at + 44])

    def size(utc, std, leaps, times, kinds, chars, width):
        return times * (width + 1) + kinds * 6 + chars + leaps * (width + 4) + std + utc

    second = 44 + size(*header(0), 4)
    counts = utc, std, leaps, times, kinds, chars = header(second)
    assert leaps == 0
    at = second + 44
    rule = data[at + size(*counts, 8):].decode().strip("\n")
    begins = struct.unpack(f">{times}q", data[at:at + times * 8])
    at += times * 8
    which = data[at:at + times]
    at += times
    names = data[at + kinds * 6:at + kinds * 6 + chars]
    out = varint(kinds)
    for i in range(kinds):
        offset, dst, name = struct.unpack(">iBB", data[at + i * 6:at + i * 6 + 6])
        out += signed(offset) + bytes([dst]) + text(names[name:names.index(0, name)].decode())
    out += text(rule) + varint(times)
    for i, t in enumerate(begins):
        if i == 0:
            out += signed(t)
            continue
        delta = t - begins[i - 1]
        assert delta > 0
        out += varint(delta // 60 * 2) if delta % 60 == 0 else varint(delta * 2 + 1)
    if kinds > 16:
        return out + which
    which += bytes(len(which) % 2)
    return out + bytes(a | b << 4 for a, b in zip(which[::2], which[1::2]))


def main():
    root, windows, to = sys.argv[1:]
    zi = [line.split() for line in open(f"{root}/tzdata.zi")]
    version = zi[0][2]
    links = {w[2]: w[1] for w in zi if w[0] == "L"}
    names = sorted([w[1] for w in zi if w[0] == "Z"] + list(links), key=str.lower)
    names.remove("Factory")
    if "UTC" not in names:
        raise SystemExit("no UTC")
    places = {line.split("\t")[2].strip() for line in open(f"{root}/zone.tab") if line[0] != "#"}

    def primary(name):
        if STAY.get(name) in places:
            return STAY[name]
        while name in links and name not in places:
            name = links[name]
        return "UTC" if name in ("Etc/UTC", "Etc/GMT", "GMT", "Etc/UCT") else name

    number = {name: i for i, name in enumerate(names)}
    zones, which = [], {}
    for name in names:
        data = pack(open(os.path.join(root, name), "rb").read())
        if data not in which:
            which[data] = len(zones)
            zones.append(data)
        which[name] = which[data]
    out = text(version) + varint(len(zones)) + b"".join(varint(len(z)) for z in zones)
    out += text("".join(n + "\n" for n in names))
    out += b"".join(varint(which[n]) + varint(number[primary(n)]) for n in names)

    keys = {}
    for one in json.load(open(windows))["supplemental"]["windowsZones"]["mapTimezones"]:
        one = one["mapZone"]
        zone = one["_type"].split()[0]
        keys.setdefault(one["_other"], {})[one["_territory"]] = number[primary(zone)]
    out += varint(len(keys))
    for key, by in sorted(keys.items()):
        default = by.pop("001")
        by = {k: v for k, v in sorted(by.items()) if v != default and len(k) == 2 and k != "ZZ"}
        out += text(key) + varint(default) + varint(len(by))
        out += b"".join(k.encode() + varint(v) for k, v in by.items())
    names_end = len(out)
    out += b"".join(zones)
    open(to, "wb").write(out)
    print(f"{version}: {len(names)} names, {len(zones)} zones, {len(keys)} of Windows; "
          f"{names_end} + {len(out) - names_end} bytes")


main()
