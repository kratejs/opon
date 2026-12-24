#!/usr/bin/env python3
"""strings.py FROM COUNT [ROUNDS]: runs strings.js with COUNT seeds in node, the interpreter and both compilers of the engine $RUN
(examples/run), with the other settings of the environment, such as OPON_GC_STRESS. Prints what differs."""
import concurrent.futures as cf, os, subprocess, sys, tempfile

RUN = os.path.expanduser(os.environ["RUN"])
MODES = {"interpreter": {"OPON_JIT": "0"}, "jit": {}, "optimizer": {"OPON_JIT_HOT": "1", "OPON_JIT_OPT_HOT": "2"}}
TEXT = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "strings.js")).read()
first, count = int(sys.argv[1]), int(sys.argv[2])
rounds = sys.argv[3] if len(sys.argv) > 3 else "2000"


def output(command, more):
    try:
        p = subprocess.run(command, capture_output=True, text=True, env=os.environ | more, timeout=100)
    except subprocess.TimeoutExpired:
        return "(timeout)"
    return p.stdout.strip() + p.stderr.strip()[-300:] + ("" if p.returncode == 0 else f" exit {p.returncode}")


def check(seed):
    with tempfile.NamedTemporaryFile("w", suffix=".js", dir=os.environ.get("OUT"), delete=False) as f:
        f.write(f"const SEED={seed},ROUNDS={rounds};\n{TEXT}")
    want = output(["node", f.name], {})
    bad = [f"{seed} {m}: {got} instead of {want}" for m, v in MODES.items() if (got := output([RUN, f.name], v)) != want]
    os.remove(f.name)
    return bad


failures = 0
with cf.ThreadPoolExecutor(int(os.environ.get("JOBS", "2"))) as pool:
    for bad in pool.map(check, range(first, first + count)):
        failures += len(bad)
        for line in bad:
            print(line, flush=True)
print(count, "seeds,", failures, "differences")
sys.exit(failures > 0)
