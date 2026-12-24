#!/usr/bin/env python3
"""Compares the JIT's tiers with the interpreter on random programs.

    fuzz.py run [--from SEED] [--seconds 50] [--jobs 2] [--modes opt1,gc]
    fuzz.py check FILE...           programs that failed before
    fuzz.py reduce FILE MODE        shrinks one, in about 50 s, to FILE.min

RUN is the engine: `cargo build --profile perf -p opon-jit --example run`, then
RUN=<target>/perf/examples/run. The mode `gc` works only in a build with
debug assertions, whose path goes to RUN_GC; without it the mode is left out.
Programs that differ are kept in OUT (a directory, `fuzz-out` by default).
A mode in which a program took too long is marked `slow`. Emulators need more
time than the 20 s there are: LIMIT=120.
"""
import argparse, os, re, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen import program

MODES = {
    "base": dict(OPON_JIT_HOT="1", OPON_JIT_OPT="0"),
    "opt1": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="1", OPON_JIT_EXITS="1", OPON_JIT_VERIFY="1"),
    "opt3": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="3", OPON_JIT_EXITS="2"),
    "opt5": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="5", OPON_JIT_EXITS="2"),
    "opt9": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="9", OPON_JIT_EXITS="1"),
    "opt40": dict(OPON_JIT_HOT="3", OPON_JIT_OPT_HOT="40", OPON_JIT_EXITS="3"),
    "gc": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="3", OPON_JIT_EXITS="2", OPON_GC_STRESS="7"),
    # As often, but by bytes: machine code takes free cells by itself, and they lie between live ones.
    "gcb": dict(OPON_JIT_HOT="1", OPON_JIT_OPT_HOT="3", OPON_JIT_EXITS="2", OPON_GC_BYTES="200000"),
    "gcb40": dict(OPON_JIT_HOT="3", OPON_JIT_OPT_HOT="40", OPON_JIT_EXITS="3", OPON_GC_BYTES="200000"),
    # Some of what the interpreter does, it does only without a compiler.
    "gc0": dict(OPON_JIT="0", OPON_GC_STRESS="7"),
}
INTERPRETER = dict(OPON_JIT="0")
RUN, RUN_GC = os.environ.get("RUN"), os.environ.get("RUN_GC")
LIMIT = float(os.environ.get("LIMIT", 20))
OUT = os.path.abspath(os.environ.get("OUT", "fuzz-out"))


def run(path, settings, timeout=LIMIT):
    """What a program prints and its exit code."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("OPON")} | settings
    if any(k.startswith("OPON_GC") for k in settings):
        # Collecting all the time takes long on a busy machine.
        engine, timeout = RUN_GC, timeout * 5
    else:
        engine = RUN
    try:
        p = subprocess.run([engine, path], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env, timeout=timeout)
        return p.stdout, p.returncode
    except subprocess.TimeoutExpired:
        return b"", "timeout"


def with_few(path):
    """The same program with fewer allocations, for constant collection."""
    few = path + ".few"
    with open(path) as whole, open(few, "w") as f:
        f.write(whole.read().replace("const MANY = 1;", "const MANY = 0;"))
    return few


def compare(path, modes):
    """The modes that differ, or None if the interpreter gives nothing to compare with."""
    differ = []
    stressed = [m for m in modes if "OPON_GC_STRESS" in MODES[m]]
    for group in (stressed, [m for m in modes if m not in stressed]):
        if not group:
            continue
        program = with_few(path) if group is stressed else path
        want = run(program, INTERPRETER)
        got = [(m, run(program, MODES[m])) for m in group] if want[1] == 0 and want[0] else None
        if program != path:
            os.remove(program)
        if got is None:
            return None
        differ += [m + ":slow" * (result[1] == "timeout") for m, result in got if result != want]
    return differ


def fuzz(args, modes):
    end, results = time.time() + args.seconds, []

    def one(seed):
        if time.time() > end:
            return
        path = f"{OUT}/{seed}.js"
        with open(path, "w") as f:
            f.write(program(seed))
        differ = compare(path, modes)
        if differ:
            print("DIFFERS", path, *differ, flush=True)
        else:
            os.remove(path)
        results.append(differ)

    with ThreadPoolExecutor(args.jobs) as pool:
        list(pool.map(one, range(args.seed, args.seed + 100_000)))
    done = [r for r in results if r is not None]
    print(f"{len(done)} programs, {sum(map(bool, done))} differ, {len(results) - len(done)} skipped")
    if len(done) * 2 < len(results) or not done:
        sys.exit("INVALID: the interpreter fails on most programs")
    return any(done)


def check(files, modes, jobs):
    with ThreadPoolExecutor(jobs) as pool:
        results = list(pool.map(lambda f: compare(f, modes), files))
    for path, differ in zip(files, results):
        if differ is None or differ:
            print(path, "INVALID: the interpreter fails" if differ is None else " ".join(differ))
    bad = sum(r is None or bool(r) for r in results)
    print(f"{len(files)} programs, {bad} failures")
    return bad


def spans(text):
    """Bracketed parts and statements, the longest first."""
    found, stack = set(), []
    for i, ch in enumerate(text):
        start = max(text.rfind(c, 0, i) for c in ";{}\n") + 1
        if ch in "{[(":
            stack.append(i)
        elif ch in ")]}" and stack:
            j = stack.pop()
            found.add((j, i + 1))
            if ch == "}":
                found.add((max(text.rfind(c, 0, j) for c in ";{}") + 1, i + 1))
        if ch in ";\n":
            found.add((start, i + 1))
    return sorted(found, key=lambda s: s[0] - s[1])


def smaller(text):
    """Programs with one part less."""
    for a, b in spans(text):
        part = text[a:b]
        if len(part) < 2 or part[0] == "[":
            continue
        by = {"(": ["1"], "{": ["{}"]}.get(part[0], [""])
        yield from (text[:a] + new + text[b:] for new in by if len(new) < len(part))
    for m in re.finditer(r"\([^()]*\)|\b\w+ [-+*/%|&^]+ |\? [^:;]+ : ", text):
        yield text[: m.start()] + ("1" if m.group()[0] == "(" else "") + text[m.end() :]


def reduce(path, mode, seconds=50):
    end, trial = time.time() + seconds, path + ".trial"

    def differs(text):
        with open(trial, "w") as f:
            f.write(text)
        want = run(trial, INTERPRETER, 4)
        return want[1] == 0 and run(trial, MODES[mode], 4) != want

    text = open(path).read()
    if "OPON_GC_STRESS" in MODES[mode]:
        text = text.replace("const MANY = 1;", "const MANY = 0;")
    if not differs(text):
        sys.exit("it does not differ")
    found = True
    while found:
        found = False
        for candidate in smaller(text):
            if time.time() > end:
                break
            if len(candidate) < len(text) and differs(candidate):
                text, found = candidate, True
                break
    os.remove(trial)
    with open(path + ".min", "w") as f:
        f.write(text)
    print("\n".join(line for line in text.split("\n") if line.strip()))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["run", "check", "reduce"])
    parser.add_argument("files", nargs="*")
    parser.add_argument("--from", dest="seed", type=int, default=1)
    parser.add_argument("--seconds", type=float, default=50)
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--modes", default=",".join(m for m in MODES if not m.startswith("gc") or RUN_GC))
    args = parser.parse_args()
    if not RUN:
        parser.error("RUN is not set")
    os.makedirs(OUT, exist_ok=True)
    modes = args.modes.split(",")
    if args.command == "reduce":
        return reduce(*args.files)
    sys.exit(bool(fuzz(args, modes) if args.command == "run" else check(args.files, modes, args.jobs)))


main()
