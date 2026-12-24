#!/usr/bin/env python3
"""Makes data/*.bin from CLDR's JSON packages.

    generate.py <directory with the unpacked npm packages> <output directory>

The packages are cldr-core, cldr-bcp47, cldr-{numbers,dates,localenames,units,
misc}-full and cldr-cal-*-full, all of one version. See src/data.rs for the
format; the meaning of each key is next to the code here that writes it.
"""
import ctypes, glob, json, os, re, struct, sys
from multiprocessing import Pool

SEP = "\x1f"      # between the parts of a value
ABSENT = "\x7f"   # a value: the parent has the key, this locale does not
CALENDARS = ["buddhist", "chinese", "coptic", "dangi", "ethiopic", "ethiopic-amete-alem",
             "hebrew", "indian", "islamic", "islamic-civil", "islamic-tbla", "islamic-umalqura",
             "japanese", "persian", "roc"]
CAL_FILES = {"ethiopic-amete-alem": "ethiopic", "islamic-civil": "islamic",
             "islamic-tbla": "islamic", "islamic-umalqura": "islamic"}
SHORT = {"ethiopic-amete-alem": "ethioaa"}
PLURALS = ["zero", "one", "two", "few", "many"]
UNITS = """acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon gigabit
gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter megabit megabyte meter
microsecond mile mile-scandinavian milliliter millimeter millisecond minute month nanosecond ounce
percent petabyte pound second stone terabit terabyte week yard year""".split()
SECTIONS = "nculrdkzo"

SRC = OUT = None


def load(package, path):
    try:
        with open(f"{SRC}/{package}/{path}") as f:
            return json.load(f)
    except FileNotFoundError:
        return None


def supplemental(name):
    return load("cldr-core", f"supplemental/{name}.json")["supplemental"]


def main_of(package, locale, file):
    d = load(package, f"main/{locale}/{file}.json")
    return d["main"][locale] if d else {}


def put_plural(out, key, forms):
    """`forms` maps plural categories to text; those like "other" are left out."""
    other = forms.get("other")
    if other is None:
        return
    out[key] = other
    for p in PLURALS:
        if forms.get(p, other) != other:
            out[f"{key}.{p}"] = forms[p]
    for p, text in forms.items():
        if p in ("0", "1"):
            out[f"{key}.{p}"] = text


# --- Numbers --------------------------------------------------------------------------

def compact(out, key, table):
    """`key.<n>`: the pattern for n zeros."""
    forms, alpha = {}, {}
    for name, pattern in table.items():
        m = re.fullmatch(r"(10+)-count-(\w+)(-alt-alphaNextToNumber)?", name)
        if m:
            (alpha if m[3] else forms).setdefault(len(m[1]) - 1, {})[m[2]] = pattern
    for n, f in forms.items():
        put_plural(out, f"{key}.{n}", f)
    for n, f in alpha.items():
        put_plural(out, f"{key}a.{n}", f)


# Symbols that the root locale has and the JSON files leave out.
ROOT_SYMBOLS = {
    "arab": ("\u066b", "\u066c", "\u066a\u061c", "\u061c+", "\u061c-", "~", "\u0627\u0633",
             "\u221e", "NaN", ":", "", ""),
    "arabext": ("\u066b", "\u066c", "\u066a", "\u200e+\u200e", "\u200e-\u200e", "~",
                "\xd7\u06f1\u06f0^", "\u221e", "NaN", "\u066b", "", ""),
}


def numbers(locale):
    d = main_of("cldr-numbers-full", locale, "numbers").get("numbers")
    out = {}
    if not d:
        return out
    out["ns"] = d["defaultNumberingSystem"]
    other = d.get("otherNumberingSystems", {})
    out["ns.native"] = other.get("native", "")
    out["ns.traditional"] = other.get("traditional", "")
    out["ns.finance"] = other.get("finance", "")
    out["min"] = d.get("minimumGroupingDigits", "1")
    for key, s in d.items():
        m = re.fullmatch(r"symbols-numberSystem-(\w+)", key)
        if not m:
            continue
        ns = m[1]
        out[f"{ns}.s"] = SEP.join(s.get(k, "") for k in (
            "decimal", "group", "percentSign", "plusSign", "minusSign", "approximatelySign",
            "exponential", "infinity", "nan", "timeSeparator", "currencyDecimal", "currencyGroup"))
        f = d.get(f"decimalFormats-numberSystem-{ns}", {})
        out[f"{ns}.d"] = f.get("standard", "#,##0.###")
        compact(out, f"{ns}.ds", f.get("short", {}).get("decimalFormat", {}))
        compact(out, f"{ns}.dl", f.get("long", {}).get("decimalFormat", {}))
        out[f"{ns}.p"] = d.get(f"percentFormats-numberSystem-{ns}", {}).get("standard", "#,##0%")
        out[f"{ns}.e"] = d.get(f"scientificFormats-numberSystem-{ns}", {}).get("standard", "#E0")
        c = d.get(f"currencyFormats-numberSystem-{ns}", {})
        if c:
            for short, name in (("c", "standard"), ("a", "accounting")):
                out[f"{ns}.{short}"] = c[name]
                out[f"{ns}.{short}a"] = c.get(f"{name}-alphaNextToNumber", c[name])
            compact(out, f"{ns}.cs", c.get("short", {}).get("standard", {}))
            put_plural(out, f"{ns}.cu", {
                k[len("unitPattern-count-"):]: v for k, v in c.items()
                if k.startswith("unitPattern-count-")})
            sp = c.get("currencySpacing", {})
            out[f"{ns}.sp"] = SEP.join(
                sp.get(w, {}).get("insertBetween", "\xa0") for w in ("beforeCurrency", "afterCurrency"))
        m = d.get(f"miscPatterns-numberSystem-{ns}", {})
        out[f"{ns}.m"] = SEP.join((m.get("approximately", "~{0}"), m.get("range", "{0}–{1}")))
    if locale == "und":
        for ns, symbols in ROOT_SYMBOLS.items():
            out[f"{ns}.s"] = SEP.join(symbols)
    # Other systems use the Latin ones' patterns, so leave out what is equal.
    for key in [k for k in out if "." in k and not k.startswith(("latn.", "ns."))]:
        if out.get("latn." + key.split(".", 1)[1]) == out[key]:
            del out[key]
    return out


def currencies(locale):
    """`XXX`: name, symbol, narrow symbol, and separators where they are special."""
    d = main_of("cldr-numbers-full", locale, "currencies").get("numbers", {}).get("currencies", {})
    out = {}
    for code, c in d.items():
        name = c.get("displayName", "")
        parts = [name if name != code else "", c.get("symbol", ""), c.get("symbol-alt-narrow", "")]
        if parts[1] == code:
            parts[1] = ""
        parts += [c.get("decimal", ""), c.get("group", "")]
        while parts and not parts[-1]:
            parts.pop()
        if parts:
            out[code] = SEP.join(parts)
        forms = {k[len("displayName-count-"):]: v for k, v in c.items()
                 if k.startswith("displayName-count-")}
        # Looked up as the category, then "other", then the name.
        other = forms.pop("other", name)
        if other != name:
            out[f"{code}.other"] = other
        for p, text in forms.items():
            if text != other and p in PLURALS:
                out[f"{code}.{p}"] = text
    return out


def units(locale):
    """`l.meter`: long, short or narrow pattern; `.per` with a divisor."""
    d = main_of("cldr-units-full", locale, "units").get("units", {})
    out = {}
    for style in ("long", "short", "narrow"):
        table = d.get(style, {})
        out[f"{style[0]}.per"] = table.get("per", {}).get("compoundUnitPattern", "{0}/{1}")
        for name, u in table.items():
            name = name.split("-", 1)[-1]
            both = name.split("-per-")
            if any(n not in UNITS for n in both):
                continue
            key = f"{style[0]}.{name}"
            put_plural(out, key, {k[len("unitPattern-count-"):]: v for k, v in u.items()
                                  if re.fullmatch(r"unitPattern-count-\w+", k)})
            if "perUnitPattern" in u:
                out[f"{key}.per"] = u["perUnitPattern"]
    # Narrow patterns that are all equal to the short ones are left out.
    forms = lambda key: {k[len(key):]: v for k, v in out.items() if k == key or k.startswith(key + ".")}
    for key in [k for k in out if re.fullmatch(r"n\.[a-z-]+", k)]:
        if forms(key) == forms("s" + key[1:]):
            for suffix in forms(key):
                del out[key + suffix]
    return out


# --- Text -----------------------------------------------------------------------------

LISTS = {"standard": "c", "standard-short": "cs", "standard-narrow": "cn", "or": "d",
         "or-short": "ds", "or-narrow": "dn", "unit": "u", "unit-short": "us", "unit-narrow": "un"}


def lists(locale):
    d = main_of("cldr-misc-full", locale, "listPatterns").get("listPatterns", {})
    out = {}
    for name, short in LISTS.items():
        p = d.get(f"listPattern-type-{name}")
        if p:
            out[f"list.{short}"] = SEP.join(p[k] for k in ("start", "middle", "end", "2"))
    layout = main_of("cldr-misc-full", locale, "layout").get("layout", {}).get("orientation", {})
    if layout.get("characterOrder") == "right-to-left":
        out["rtl"] = "1"
    return out


FIELDS = {"era": "era", "year": "year", "quarter": "quarter", "month": "month", "week": "weekOfYear",
          "weekday": "weekday", "day": "day", "dayperiod": "dayPeriod", "hour": "hour",
          "minute": "minute", "second": "second", "zone": "timeZoneName"}


def relative(locale):
    """`f.l.day` names a field; `day.l.-1` is "yesterday", `day.l.+` "in {0} days"."""
    d = main_of("cldr-dates-full", locale, "dateFields").get("dates", {}).get("fields", {})
    out = {}
    for field, name in FIELDS.items():
        for suffix, style in (("", "l"), ("-short", "s"), ("-narrow", "n")):
            f = d.get(field + suffix)
            if not f:
                continue
            if "displayName" in f:
                out[f"f.{style}.{name}"] = f["displayName"]
            for k, v in f.items():
                if k.startswith("relative-type-"):
                    n = k[len("relative-type-"):]
                    if n in ("-2", "-1", "0", "1", "2"):
                        out[f"{field}.{style}.{n}"] = v
                elif k.startswith("relativeTime-type-"):
                    sign = "+" if k.endswith("future") else "-"
                    put_plural(out, f"{field}.{style}.{sign}", {
                        p[len("relativeTimePattern-count-"):]: t for p, t in v.items()})
    return out


# --- Dates ----------------------------------------------------------------------------

WIDTHS = {"abbreviated": "a", "narrow": "n", "wide": "w", "short": "s"}
PERIODS = ["am", "pm", "midnight", "noon", "morning1", "morning2", "afternoon1", "afternoon2",
           "evening1", "evening2", "night1", "night2"]
DAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"]
APPEND = {"Day": "d", "Day-Of-Week": "E", "Era": "G", "Hour": "h", "Minute": "m", "Month": "M",
          "Quarter": "Q", "Second": "s", "Timezone": "v", "Week": "w", "Year": "y"}


def names(d):
    """Names of months and so on: `M.fa`, `E.sw`, ..."""
    out = {}
    for ctx, c in (("format", "f"), ("stand-alone", "s")):
        for width, w in WIDTHS.items():
            t = d.get("months", {}).get(ctx, {}).get(width)
            if t:
                keys = sorted((k for k in t if k.isdigit()), key=int)
                out[f"M.{c}{w}"] = SEP.join(t[k] for k in keys)
                if "7-yeartype-leap" in t:
                    out[f"M.{c}{w}.leap"] = t["7-yeartype-leap"]
            t = d.get("monthPatterns", {}).get(ctx, {}).get(width)
            if t:
                out[f"Mp.{c}{w}"] = t["leap"]
            t = d.get("days", {}).get(ctx, {}).get(width)
            if t:
                out[f"E.{c}{w}"] = SEP.join(t[k] for k in DAYS)
            t = d.get("quarters", {}).get(ctx, {}).get(width)
            if t:
                out[f"Q.{c}{w}"] = SEP.join(t[k] for k in "1234")
            t = d.get("dayPeriods", {}).get(ctx, {}).get(width)
            if t:
                # What equals the root's text counts as missing, and what is
                # missing is taken from the wide form.
                wide = d["dayPeriods"][ctx]["wide"]
                t = {k: wide[k] if v == k.upper() and width == "abbreviated" else v for k, v in t.items()}
                out[f"a.{c}{w}"] = SEP.join(t.get(k, "") for k in PERIODS)
    t = d.get("monthPatterns", {}).get("numeric", {}).get("all")
    if t:
        out["Mp.n"] = t["leap"]
    t = d.get("cyclicNameSets", {}).get("years", {}).get("format", {}).get("abbreviated")
    if t:
        out["cyclic"] = SEP.join(t[k] for k in sorted(t, key=int))
    for name, w in (("eraNames", "w"), ("eraAbbr", "a"), ("eraNarrow", "n")):
        t = d.get("eras", {}).get(name)
        if t:
            keys = sorted((k for k in t if k.isdigit()), key=int)
            # Of the Japanese eras, only those of the solar calendar.
            keys = [k for k in keys if len(keys) < 100 or int(k) >= 232]
            out[f"G.{w}"] = SEP.join(t[k] for k in keys)
    return out


def patterns(d):
    """`df` and so on: patterns, full to short. `s.<skeleton>`, `i.<skeleton>.<field>`."""
    out = {}
    def text(v):
        if isinstance(v, str):
            return v
        # Some write numbers in a system of their own, as in "d=hanidays".
        return v["_value"] + ("\x1e" + v["_numbers"] if "_numbers" in v else "")
    for name, key in (("dateFormats", "df"), ("timeFormats", "tf")):
        if name in d:
            out[key] = SEP.join(text(d[name][k]) for k in ("full", "long", "medium", "short"))
    t = d.get("dateTimeFormats", {})
    for name, key in ((None, "dt"), ("atTime", "at")):
        for s in ([t] if name is None else [t.get(name), d.get(f"dateTimeFormats-{name}", {}).get("standard")]):
            if s and "full" in s:
                out[key] = SEP.join(text(s[k]) for k in ("full", "long", "medium", "short"))
    for k, v in t.get("availableFormats", {}).items():
        if "-alt-" in k or ("-count-" in k and not k.endswith("-count-other")):
            continue
        out["s." + k.replace("-count-other", "")] = v
    for k, v in t.get("appendItems", {}).items():
        if k in APPEND:
            out[f"p.{APPEND[k]}"] = v
    for k, v in t.get("intervalFormats", {}).items():
        if k == "intervalFormatFallback":
            out["i"] = v
        elif isinstance(v, dict):
            for f, p in v.items():
                if "-alt-" not in f:
                    out[f"i.{k}.{f}"] = p
    return out


def calendar_of(locale, name):
    file = CAL_FILES.get(name, name)
    package = "cldr-dates-full" if name in ("gregorian", "generic") else f"cldr-cal-{file}-full"
    d = main_of(package, locale, f"ca-{name}")
    return d.get("dates", {}).get("calendars", {}).get(name, {})


def dates(locale):
    """`d`: names and patterns of the Gregorian calendar. `k`: "generic.",
    whose patterns the others use, and for each what differs."""
    d = calendar_of(locale, "gregorian")
    names_g = names(d)
    gregory = {**names_g, **patterns(d)}
    generic = patterns(calendar_of(locale, "generic"))
    other = {f"generic.{k}": v for k, v in generic.items()}
    for c in CALENDARS:
        d = calendar_of(locale, c)
        if not d:
            continue
        short = SHORT.get(c, c)
        n = names(d)
        for k, v in n.items():
            if names_g.get(k) != v:
                other[f"{short}.{k}"] = v
        p = patterns(d)
        for k, v in p.items():
            if generic.get(k) != v:
                other[f"{short}.{k}"] = v
        if p:
            for k in generic:
                if k not in p:
                    other[f"{short}.{k}"] = ABSENT
    # The Islamic calendars share everything.
    for c in ("islamic-civil", "islamic-tbla", "islamic-umalqura"):
        for k in [k for k in other if k.startswith(c + ".")]:
            if other.get("islamic" + k[len(c):]) == other[k]:
                del other[k]
    return gregory, other


def zones(locale):
    """`z.<zone>`: city, then long and short names; `m.<metazone>`: those."""
    d = main_of("cldr-dates-full", locale, "timeZoneNames").get("dates", {}).get("timeZoneNames", {})
    out = {}
    if not d:
        return out
    def six(z):
        return [z.get(w, {}).get(k, "") for w in ("long", "short")
                for k in ("generic", "standard", "daylight")]
    def join(parts):
        while parts and not parts[-1]:
            parts.pop()
        return SEP.join(parts)
    out["f"] = SEP.join(d.get(k, "") for k in (
        "hourFormat", "gmtFormat", "gmtZeroFormat", "regionFormat", "regionFormat-type-daylight",
        "regionFormat-type-standard", "fallbackFormat"))
    def walk(prefix, t):
        for k, v in t.items():
            name = f"{prefix}{k}"
            if isinstance(v, dict) and not {"exemplarCity", "long", "short"} & v.keys():
                walk(name + "/", v)
            elif isinstance(v, dict):
                text = join([v.get("exemplarCity", "")] + six(v))
                if text and text != name.rsplit("/", 1)[-1].replace("_", " "):
                    out[f"z.{name}"] = text
    walk("", d.get("zone", {}))
    for k, v in d.get("metazone", {}).items():
        text = join(six(v))
        if text:
            out[f"m.{k}"] = text
    return out


def display(locale):
    out = {}
    def get(file, key):
        return main_of("cldr-localenames-full", locale, file).get("localeDisplayNames", {}).get(key, {})
    for file, key, short in (("languages", "languages", "l"), ("scripts", "scripts", "s"),
                             ("territories", "territories", "r"), ("variants", "variants", "v")):
        for k, v in get(file, key).items():
            code, _, alt = k.partition("-alt-")
            if v == code and not alt or alt not in ("", "short"):
                continue
            out[f"{short}.{code}" + {"": "", "short": ".s"}[alt]] = v
    for k, v in get("localeDisplayNames", "types").get("calendar", {}).items():
        if k != "core" and "-alt-" not in k:
            k = {"gregorian": "gregory", "ethiopic-amete-alem": "ethioaa"}.get(k, k)
            out[f"c.{k}"] = v
    p = get("localeDisplayNames", "localeDisplayPattern")
    if p:
        out["p"] = SEP.join(p[k] for k in ("localePattern", "localeSeparator"))
    return out


def flatten(locale):
    gregory, other = dates(locale)
    parts = (numbers(locale), currencies(locale), units(locale), lists(locale), relative(locale),
             gregory, other, zones(locale), display(locale))
    for part in parts:
        for k, v in part.items():
            assert "\n" not in k + v and "\t" not in k, (locale, k, v)
    return locale, dict(zip(SECTIONS, parts))


# --- What does not depend on the locale -----------------------------------------------

def core_data():
    out = {}
    alias = supplemental("aliases")["metadata"]["alias"]
    for kind, short in (("languageAlias", "la"), ("scriptAlias", "sa"), ("territoryAlias", "ta"),
                        ("variantAlias", "va"), ("subdivisionAlias", "da")):
        for k, v in alias[kind].items():
            out[f"{short}.{k}"] = v["_replacement"]
    # Aliases of the values of Unicode and transform extensions.
    for path in sorted(glob.glob(f"{SRC}/cldr-bcp47/bcp47/*.json")):
        if path.endswith("timezone.json"):
            continue
        for ext, keys in json.load(open(path))["keyword"].items():
            for key, types in keys.items():
                if not isinstance(types, dict):
                    continue
                for name, t in types.items():
                    if not isinstance(t, dict):
                        continue
                    if "_preferred" in t:
                        out[f"{ext}a.{key}.{name}"] = t["_preferred"]
                        continue
                    for a in t.get("_alias", "").split():
                        if a != name:
                            out[f"{ext}a.{key}.{a}"] = name
    for kind, short in (("cardinal", "pc"), ("ordinal", "po")):
        file = "plurals" if kind == "cardinal" else "ordinals"
        for lang, rules in supplemental(file)[f"plurals-type-{kind}"].items():
            text = []
            for k, v in rules.items():
                rule = v.split("@")[0].strip()
                if rule:
                    text.append(k[len("pluralRule-count-"):] + ":" + rule)
            out[f"{short}.{lang}"] = ";".join(text)
    for lang, ranges in supplemental("pluralRanges")["plurals"].items():
        text = []
        for k, v in ranges.items():
            m = re.fullmatch(r"pluralRange-start-(\w+)-end-(\w+)", k)
            text.append(f"{m[1]} {m[2]} {v}")
        out[f"pr.{lang}"] = ";".join(text)
    week = supplemental("weekData")["weekData"]
    for kind, short in (("firstDay", "wf"), ("minDays", "wm"), ("weekendStart", "ws"), ("weekendEnd", "we")):
        for k, v in week[kind].items():
            if "-alt-" not in k:
                out[f"{short}.{k}"] = str(DAYS.index(v) or 7) if v in DAYS else v
    for k, v in supplemental("timeData")["timeData"].items():
        out[f"hc.{k.replace('_', '-')}"] = v["_preferred"] + " " + v["_allowed"]
    for k, v in supplemental("calendarPreferenceData")["calendarPreferenceData"].items():
        out[f"cp.{k}"] = " ".join(v)
    for k, v in supplemental("currencyData")["currencyData"]["fractions"].items():
        if v["_digits"] != "2":
            out[f"cd.{k}"] = v["_digits"]
    for k, v in supplemental("numberingSystems")["numberingSystems"].items():
        if v["_type"] == "numeric":
            out[f"nu.{k}"] = v["_digits"]
    for lang, rules in supplemental("dayPeriods")["dayPeriodRuleSet"].items():
        text = []
        for k, v in rules.items():
            if k in PERIODS:
                a = v.get("_from", v.get("_at"))
                b = v.get("_before", a)
                text.append(f"{PERIODS.index(k)} {int(a[:2])} {int(b[:2])}")
        out[f"dp.{lang}"] = ";".join(text)
    out["default"] = " ".join(load("cldr-core", "defaultContent.json")["defaultContent"])
    for key, rtl in (("rtl", "YES"), ("ltr", "NO")):
        scripts = load("cldr-core", "scriptMetadata.json")["scriptMetadata"]
        out[key] = " ".join(sorted(k for k, v in scripts.items() if v.get("rtl") == rtl))
    return out


def likely_data():
    out = {}
    for k, v in supplemental("likelySubtags")["likelySubtags"].items():
        out[k] = v
    return out


def zone_data():
    """`z.<zone>`: metazones with the minutes since the epoch from which they
    are used. `g.<metazone>.<region>`: its zone there. `c.<region>`: zones.
    `b.<code>`: the zone that a `tz` value stands for."""
    import calendar as cal, time
    out = {}
    meta = supplemental("metaZones")["metaZones"]
    def minutes(text):
        return cal.timegm(time.strptime(text, "%Y-%m-%d %H:%M")) // 60 if text else None
    def walk(prefix, t):
        for k, v in t.items():
            if isinstance(v, dict):
                walk(f"{prefix}{k}/", v)
                continue
            text, end = [], None
            for use in (u["usesMetazone"] for u in v):
                start = minutes(use.get("_from"))
                if end is not None and start != end:
                    text.append(f"{end} -")
                text.append(f"{'' if start is None else start} {use['_mzone']}")
                end = minutes(use.get("_to"))
            if end is not None:
                text.append(f"{end} -")
            out[f"z.{prefix}{k}"] = ";".join(text)
    walk("", meta["metazoneInfo"]["timezone"])
    for z in (m["mapZone"] for m in meta["metazones"]):
        out[f"g.{z['_other']}.{z['_territory']}"] = z["_type"]
    regions, aliases = {}, {}
    for code, z in load("cldr-bcp47", "bcp47/timezone.json")["keyword"]["u"]["tz"].items():
        if not isinstance(z, dict):
            continue
        if "_preferred" in z:
            out[f"p.{code}"] = z["_preferred"]
        if "_alias" not in z:
            continue
        zones = z["_alias"].split()
        out[f"b.{code}"] = " ".join(zones)
        for alias in zones:
            if re.fullmatch(r"\w{3,8}", alias) and alias.lower() != code:
                aliases[alias.lower()] = code
        if "_iana" in z:
            out[f"i.{code}"] = z["_iana"]
        region = z.get("_region", code[:2].upper() if len(code) == 5 else "")
        if region and not z.get("_deprecated"):
            regions.setdefault(region, []).append(z.get("_iana", zones[0]))
    for name, code in aliases.items():
        if f"b.{name}" not in out:
            out.setdefault(f"p.{name}", code)
    for region, zones in regions.items():
        out[f"c.{region}"] = " ".join(sorted(zones))
    for k, v in supplemental("primaryZones")["primaryZones"].items():
        out[f"q.{k}"] = v
    return out


# --- Compression ----------------------------------------------------------------------

class Lzma:
    """Raw LZMA with a preset dictionary, which Python's module cannot do."""
    class Options(ctypes.Structure):
        _fields_ = [("dict_size", ctypes.c_uint32), ("preset_dict", ctypes.c_char_p),
                    ("preset_dict_size", ctypes.c_uint32), ("lc", ctypes.c_uint32),
                    ("lp", ctypes.c_uint32), ("pb", ctypes.c_uint32), ("mode", ctypes.c_int),
                    ("nice_len", ctypes.c_uint32), ("mf", ctypes.c_int), ("depth", ctypes.c_uint32),
                    ("reserved", ctypes.c_uint8 * 256)]

    class Filter(ctypes.Structure):
        _fields_ = [("id", ctypes.c_uint64), ("options", ctypes.c_void_p)]

    def __init__(self):
        self.lib = ctypes.CDLL("liblzma.so.5")

    def compress(self, data, preset=b"", lc=3, pb=0):
        o = self.Options()
        assert not self.lib.lzma_lzma_preset(ctypes.byref(o), 9 | 1 << 31)
        # A large dictionary costs more to set up than these blocks to compress.
        size = max(4096, len(data) + len(preset))
        o.dict_size, o.lc, o.lp, o.pb = size, lc, 0, pb
        o.preset_dict, o.preset_dict_size = preset or None, len(preset)
        filters = (self.Filter * 2)()
        filters[0].id, filters[0].options = 0x4000000000000001, ctypes.addressof(o)
        filters[1].id = 0xFFFFFFFFFFFFFFFF
        out = ctypes.create_string_buffer(len(data) + 1024)
        size = ctypes.c_size_t(0)
        code = self.lib.lzma_raw_buffer_encode(
            filters, None, data, ctypes.c_size_t(len(data)), out, ctypes.byref(size),
            ctypes.c_size_t(len(out)))
        assert code == 0, code
        return out.raw[:size.value]


def text_of(table):
    return "".join(f"{k}\t{v}\n" for k, v in sorted(table.items(), key=lambda x: x[0].encode())).encode()


def compress_job(job):
    data, preset = job
    return Lzma().compress(data, preset)


def write_container(path, blocks):
    """Name, offset, compressed and full size of each block; see src/data.rs."""
    head, body = [], b""
    for name, data, raw in blocks:
        head.append(struct.pack("<B", len(name)) + name.encode() + struct.pack("<III", len(body), len(data), raw))
        body += data
    head = b"".join(head)
    with open(path, "wb") as f:
        f.write(struct.pack("<II", len(blocks), len(head) + 8) + head + body)


def main():
    global SRC, OUT
    SRC, OUT = sys.argv[1:3]
    locales = [l for l in load("cldr-core", "availableLocales.json")["availableLocales"]["full"]]
    levels = load("cldr-core", "coverageLevels.json")["effectiveCoverageLevels"]
    # Some have a directory for only part of the packages.
    locales = sorted(l for l in locales if os.path.exists(f"{SRC}/cldr-numbers-full/main/{l}/numbers.json"))
    parents = supplemental("parentLocales")["parentLocales"]["parentLocale"]
    defaults = set(load("cldr-core", "defaultContent.json")["defaultContent"])
    likely = supplemental("likelySubtags")["likelySubtags"]

    def parent(l):
        if l in parents:
            return "root" if parents[l] == "und" else parents[l]
        up = l.rpartition("-")[0]
        # Another script than the usual one is another language.
        if "-" in l and len(l.split("-")) == 2 and len(l.split("-")[1]) == 4:
            if likely.get(l.split("-")[0], "--").split("-")[1] != l.split("-")[1]:
                return "root"
        return up or "root"

    with Pool(3) as pool:
        flat = dict(pool.map(flatten, locales, chunksize=8))
        flat.setdefault("root", flat.get("und"))
        flat.pop("und", None)

        def known_parent(l):
            p = parent(l)
            while p not in flat:
                p = parent(p)
            return p

        modern = {l for l in flat if l == "root"}
        for l in flat:
            up = l
            while up != "root":
                if levels.get(up) == "modern":
                    modern.add(l)
                    break
                up = parent(up)
        for l in list(modern):
            while l != "root":
                l = known_parent(l)
                modern.add(l)

        def write(name, chosen):
            groups = {}
            for l in sorted(chosen):
                groups.setdefault(l.split("-")[0], []).append(l)
            jobs, names = [], []

            def block(group, s):
                chunks = []
                for l in groups[group]:
                    table = flat[l][s]
                    if l != "root":
                        up = flat[known_parent(l)][s]
                        table = {k: v for k, v in table.items() if up.get(k) != v}
                        # The JSON files leave the symbols of the root locale out.
                        table.update({k: ABSENT for k in up
                                      if k not in flat[l][s] and k not in ("arab.s", "arabext.s")})
                    if table:
                        chunks.append(b"\x02" + l.encode() + b"\n" + text_of(table))
                return b"".join(chunks)

            presets = {s: block("en", s) for s in SECTIONS}
            for g in sorted(groups):
                for s in SECTIONS:
                    data = presets[s] if g == "en" else block(g, s)
                    if data:
                        names.append(f"{g}.{s}")
                        jobs.append((data, b"" if g == "en" else presets[s]))
            packed = pool.map(compress_job, jobs, chunksize=4)
            write_container(f"{OUT}/{name}.bin", [(n, p, len(j[0])) for n, p, j in zip(names, packed, jobs)])
            sizes = {s: sum(len(p) for n, p in zip(names, packed) if n.endswith("." + s)) for s in SECTIONS}
            print(name, len(chosen), "locales", sum(sizes.values()), sizes)
            return {n: len(j[0]) for n, j in zip(names, jobs)}

        raw = write("locales", modern)
        print({k: v for k, v in raw.items() if k.startswith(("en.", "de.", "root.", "zh."))})
        write("locales-full", set(flat))
        core = core_data()
        core["parents"] = " ".join(f"{l} {known_parent(l)}" for l in sorted(flat)
                                   if l != "root" and known_parent(l) != (l.rpartition("-")[0] or "root"))
        blocks = []
        for name, table in (("core", core), ("likely", likely_data()), ("zones", zone_data())):
            text = text_of(table)
            blocks.append((name, Lzma().compress(text), len(text)))
        write_container(f"{OUT}/core.bin", blocks)
        print([(b[0], len(b[1]), b[2]) for b in blocks])
        for file, chosen in (("locales", modern), ("locales-full", set(flat))):
            with open(f"{OUT}/{file}.txt", "w") as f:
                f.write("\n".join(sorted(chosen - {"root"})) + "\n")
        print("not in the default set:", " ".join(sorted({l.split("-")[0] for l in set(flat) - modern})))


if __name__ == "__main__":
    main()
