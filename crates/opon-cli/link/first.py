#!/usr/bin/env python3
"""Writes first.txt anew: which functions the linker puts at the start of the command.

    first.py target/release/opon [PROGRAM.js ...]

Do this now and then, after larger changes. Functions that are missing from the list lie scattered over the file, and each brings 64 KiB
of it into the memory of every process that calls it. Without programs, those of the compiler's tests are taken.

Each program runs once with and once without machine code, with a breakpoint at every function that goes away when it is hit. Needs Linux
on x86-64, `nm`, and an executable with symbols. The settings are those for ordinary runs; a program that fails counts all the same.
"""
import collections, concurrent.futures, ctypes, glob, os, re, signal, struct, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
LIMIT = 40  # seconds for a program
TRACEME, CONT, GETREGS, SETREGS = 0, 7, 12, 13
RIP = 16  # in user_regs_struct, in words
libc = ctypes.CDLL(None, use_errno=True)
libc.ptrace.argtypes = [ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]
libc.ptrace.restype = ctypes.c_long


def functions(engine):
    """Address in the file -> names. Functions that are the same are one, with several names."""
    found = collections.defaultdict(list)
    for line in subprocess.run(["nm", "-S", engine], capture_output=True, text=True, check=True).stdout.splitlines():
        words = line.split()
        if len(words) == 4 and words[2] in "tTwW":
            found[int(words[0], 16)].append(words[3])
    return found


def entered(job):
    """The addresses of `starts` that a run gets to, in order. Its own process, as tracing belongs to a thread."""
    engine, starts, program, settings = job
    child = os.fork()
    if child == 0:
        out = os.open("/dev/null", os.O_WRONLY)
        os.dup2(out, 1), os.dup2(out, 2)
        libc.personality(0x0040000)  # addresses are the same every time
        libc.ptrace(TRACEME, 0, None, None)
        os.execve(engine, [engine, program], os.environ | settings)
    os.waitpid(child, 0)
    path = os.path.realpath(engine)
    with open(f"/proc/{child}/maps") as maps:
        base = min(int(line.split("-")[0], 16) for line in maps if line.rstrip().endswith(path))
    memory = os.open(f"/proc/{child}/mem", os.O_RDWR)
    before = {}
    for start in starts:
        before[start] = os.pread(memory, 1, base + start)
        os.pwrite(memory, b"\xcc", base + start)
    signal.signal(signal.SIGALRM, lambda *_: os.kill(child, signal.SIGKILL))
    signal.alarm(LIMIT)
    registers, seen, deliver = ctypes.create_string_buffer(27 * 8), [], 0
    while True:
        libc.ptrace(CONT, child, None, deliver)
        _, status = os.waitpid(child, 0)
        if not os.WIFSTOPPED(status):
            break
        deliver = os.WSTOPSIG(status)
        if deliver != signal.SIGTRAP:
            continue
        deliver = 0
        libc.ptrace(GETREGS, child, None, registers)
        at = struct.unpack_from("Q", registers, RIP * 8)[0] - 1
        if (at - base) in before:
            os.pwrite(memory, before.pop(at - base), at)
            struct.pack_into("Q", registers, RIP * 8, at)
            libc.ptrace(SETREGS, child, None, registers)
            seen.append(at - base)
    signal.alarm(0)
    os.close(memory)
    return seen


def main():
    engine = os.path.abspath(sys.argv[1])
    programs = sys.argv[2:] or sorted(glob.glob(f"{HERE}/../../opon-jit/tests/js/*.js"))
    names = functions(engine)
    with tempfile.NamedTemporaryFile("w", suffix=".js", dir=os.path.dirname(engine)) as empty:
        empty.write("1 + 1;\n")
        empty.flush()
        jobs = [(engine, sorted(names), p, s) for p in [empty.name, *programs] for s in ({}, {"OPON_JIT": "0", "OPON_NO_JIT": "1"})]
        with concurrent.futures.ProcessPoolExecutor(2) as pool:
            runs = list(pool.map(entered, jobs))
    first_seen, users = {}, collections.defaultdict(set)
    for number, run in enumerate(runs):
        for place, at in enumerate(run):
            first_seen.setdefault(at, place)
            users[at].add(number)
    at_start = set(runs[0]) | set(runs[1])

    def order(at):
        """What a start needs. Then what many programs need, the most needed first. Then what few need, together with
        the rest of the same program. The compiler's own functions come last, as they are of no use without it."""
        programs = {n // 2 for n in users[at]}
        only_compiled = all(n % 2 == 0 for n in users[at])
        common = len(programs) * 6 >= len(jobs) // 2
        if at in at_start:
            return 0, 0, 0, first_seen[at]
        return 1 + only_compiled, not common, -len(programs) if common else min(programs), first_seen[at]

    wanted = sorted(users, key=order)
    lines = []
    for at in wanted:
        for name in names[at]:
            # The hash of a crate changes with every version of it and of the compiler.
            name = re.sub(r"Cs[0-9A-Za-z]+_", "Cs*_", name)
            # The rest of a long name is types. Others that begin alike do no harm.
            name = name[:100] + "*" if len(name) > 100 else name
            if name.startswith("_R") and name not in lines:
                lines.append(name)
    with open(f"{HERE}/first.txt", "w") as out:
        out.write("# Written by first.py: the functions of an empty program, then others by how many programs enter them. `*` is the hash of a crate.\n")
        out.write("# A name that no longer exists does no harm.\n" + "\n".join(lines) + "\n")
    print(f"{len(runs)} runs, {len(at_start)} functions at the start, {len(wanted)} in the list")


if __name__ == "__main__":
    main()
