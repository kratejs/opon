//! `std`, `os` and `bjson`, beyond what quickjs-ng's own tests check.

mod common;
use common::{Directory, eval};

#[test]
fn printf() {
    eval(
        "import { sprintf } from 'std';
         console.log(sprintf('%05.1f|%-5s|%+d|%e|%g|%a|%c%c|%o|%#x|%5.2s|%%', 3.14159, 'ab', 5, 12345.678, 1e-5, 1.5, 65, 'é', 8, 255, 'xyz'));
         console.log(sprintf('%d|%ld|%u|%lu|%x', 2 ** 31, 2 ** 31, -1, -1n, -1), sprintf('%.0f|%.3g|%G', 2.5, 1234.5, 1e-10));
         console.log(sprintf('%*d|%-*d|%.*f', 5, 42, 5, 42, 2, Math.PI), sprintf('%5.3d|% d|%i', 7, 7, NaN), sprintf('%f %E', Infinity, NaN));
         for (const args of [['%d'], ['%y', 1], ['%']]) try { sprintf(...args) } catch (e) { console.log(e.name) }",
    )
    .prints(
        "003.1|ab   |+5|1.234568e+04|1e-05|0x1.8p+0|Aé|10|0xff|   xy|%\n\
         -2147483648|2147483648|4294967295|18446744073709551615|ffffffff 2|1.23e+03|1E-10\n   \
         42|42   |3.14   007| 7|0 inf NAN\n\
         ReferenceError\nTypeError\nTypeError"
            .replace("\n42|", "\n   42|")
            .as_str(),
    );
}

#[test]
fn files() {
    eval(
        "import * as std from 'std';
         const f = std.tmpfile(); f.puts('one\\ntwo'); f.seek(0, std.SEEK_SET);
         console.log(f.getline(), f.tell(), f.getline(), f.getline(), f.eof(), f.tello());
         f.seek(-3, std.SEEK_END); f.puts('TW'); f.seek(0, std.SEEK_SET);
         console.log(f.getByte(), f.readAsString(5), f.tell(), f.error()); f.close();
         try { f.puts('x') } catch (e) { console.log(e.message) }
         const err = {}; console.log(std.open('/nope', 'r', err), err.errno === std.Error.ENOENT);
         const p = std.popen('exit 3', 'w'); console.log(p.close() >> 8, std.loadFile('/nope'));",
    )
    .prints("one 4 two null true 7n\n111 ne\nTW 6 false\ninvalid file handle\nnull true\n3 null");
}

#[test]
fn processes() {
    eval(
        "import * as os from 'os';
         console.log(os.exec(['sh', '-c', 'exit 7']), os.exec(['no-such-program']), os.exec(['sh', '-c', 'kill -9 $$']));
         console.log(os.exec(['pwd'], { cwd: '/' }), os.stat('/nope'), os.close(999));
         os.signal(os.SIGUSR1, () => console.log('signal')); os.kill(os.getpid(), os.SIGUSR1);
         os.setTimeout(() => {}, 20);",
    )
    .prints("7 127 -9\n/\n0 [ null, 2 ] -9\nsignal");
}

#[test]
fn workers() {
    let d = Directory::new(&[
        (
            "worker.ts",
            "import * as os from 'os'; const parent: any = os.Worker.parent; let n: number = 0;
             parent.onmessage = ({ data }: { data: any }) => {
                 if (data === 'end') return parent.onmessage = null;
                 if (data.shared) Atomics.add(new Int32Array(data.shared), 0, 5);
                 parent.postMessage([++n, data]);
             };",
        ),
        (
            "main.js",
            "import * as os from 'os';
             const worker = new os.Worker('./worker.ts'); const shared = new SharedArrayBuffer(8);
             const value = { map: new Map([[1, 2n]]) }; value.self = value; let count = 0;
             worker.onmessage = ({ data }) => {
                 if (++count === 1) console.log(data[1].self === data[1], data[1].map);
                 if (count === 502) { console.log(new Int32Array(shared)[0], data[0]); worker.postMessage('end'); }
             };
             worker.postMessage(value);
             for (let i = 0; i < 500; i++) worker.postMessage(i);
             worker.postMessage({ shared });
             try { worker.postMessage(() => 1) } catch (e) { console.log(e.name) }",
        ),
        ("throws.js", "throw new Error('inside')"),
        ("parent.js", "import { Worker } from 'os'; new Worker('./throws.js').onmessage = () => {}"),
    ]);
    // The worker's end lets the program end, though it still has a handler.
    d.run(&["main.js"])
        .prints("TypeError\ntrue Map(1) { 1 => 2n }\n5 502");
    let ran = d.run(&["parent.js"]);
    assert_eq!(ran.code, Some(0));
    assert!(ran.err.contains("Error: inside"), "{}", ran.err);
}

#[test]
fn compiled_values() {
    eval(
        "import * as std from 'std'; import * as bjson from 'bjson';
         console.log(String(std.evalScript('1', { compile_only: true })), await std.evalScript('await 5', { async: true }));
         const code = std.evalScript('globalThis.ran = 1; export {}', { compile_only: true, compile_module: true });
         const bytes = bjson.write(code, bjson.WRITE_OBJ_BYTECODE);
         try { bjson.read(bytes) } catch (e) { console.log(e.message) }
         await std.evalScript(bjson.read(bytes, 0, bytes.byteLength, bjson.READ_OBJ_BYTECODE), { eval_module: true });
         console.log(ran);",
    )
    .prints("[function bytecode] { value: 5 }\nno bytecode allowed\n1");
}

#[test]
fn stack_traces() {
    eval(
        "async function f() { await g() }
         async function g() { await 0; throw new Error('deep') }
         await f().catch(e => console.log(e.stack.split('\\n').map(l => l.trim()).join(', ')));
         Error.prepareStackTrace = (_, sites) => sites;
         const [site] = new Error().stack; Error.prepareStackTrace = undefined;
         console.log(site.getLineNumber(), site.getFileName(), site.isConstructor(), String(site));",
    )
    .prints(
        "Error: deep, at g ([eval]:2:46), at async f ([eval]:1:22)\n\
         5 [eval] false [eval]:5:25",
    );
}
