"""Regenerates src/date/names.rs from the zone names node prints for the last
standard and daylight period of each zone.

    python3 tools/zone_names.py src/date/names.rs [zoneinfo directory]

The zone files should be of the tzdata release node uses
(`node -p process.versions.tz`), compiled with zic if need be.
"""
import json,subprocess,sys,datetime as D
from zoneinfo import ZoneInfo
import zoneinfo,os
if len(sys.argv)>2: zoneinfo.reset_tzpath(to=[os.path.abspath(sys.argv[2])])
names=set(); link={}
for l in open('/usr/share/zoneinfo/tzdata.zi'):
    p=l.split()
    if p[0]=='Z': names.add(p[1])
    if p[0]=='L': names.add(p[2]); link[p[2]]=p[1]
names.discard('Factory')
U=D.timezone.utc; ask={}
for n in sorted(names):
    m=n
    while m in link: m=link[m]
    z=ZoneInfo(m); got={}
    t=D.datetime(2026,7,1,tzinfo=U)
    while len(got)<2 and t.year>1970:
        l=t.astimezone(z); d=bool(l.dst())
        # tm_isdst through the platform-independent data.
        got.setdefault(d,int(t.timestamp()*1000)); t-=D.timedelta(days=9)
    ask[n]=[got.get(False),got.get(True)]
js='''const a=JSON.parse(require("fs").readFileSync(0,"utf8"));const o={};
for(const [z,ts] of Object.entries(a)){process.env.TZ=z;
if(new Date(ts[0]??ts[1]).toString()===""){continue}
o[z]=ts.map(t=>t===null?null:/\\((.*)\\)$/.exec(new Date(t).toString())[1])}
process.stdout.write(JSON.stringify(o))'''
r=json.loads(subprocess.run(['node','-e',js],input=json.dumps(ask),capture_output=True,text=True,check=True).stdout)
g={}
for z,(s,d) in r.items():
    ok=lambda v: v if v and not v.startswith('GMT') else ''
    s,d=ok(s),ok(d)
    if s or d: g.setdefault((s,d),[]).append(z)
o='''//! English names of time zones, as V8 prints them for the zones' most recent
//! standard and daylight periods. Generated from ICU through node.

/// Standard name, daylight name (empty if unknown), zones.
#[rustfmt::skip]
static NAMES: &[(&str, &str, &str)] = &[
'''
for (s,d),z in sorted(g.items()): o+='    (%s, %s, "%s"),\n'%(json.dumps(s,ensure_ascii=False),json.dumps(d,ensure_ascii=False),' '.join(z))
o+='''];

pub(super) fn lookup(zone: &str, dst: bool) -> Option<&'static str> {
    let (standard, daylight, _) = NAMES
        .iter()
        .find(|(_, _, zones)| zones.split(' ').any(|z| z == zone))?;
    let name = if dst { daylight } else { standard };
    (!name.is_empty()).then_some(name)
}
'''
open(sys.argv[1],'w').write(o); print(len(g),'groups',len(r),'zones',len(o),'bytes')
