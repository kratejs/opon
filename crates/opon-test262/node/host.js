// Lets Node stand in for the engine, to check the runner itself.
//
//   opon-test262 --engine 'node --experimental-vm-modules --no-warnings node/host.js'
//   opon-test262 --shell  'node --experimental-vm-modules --no-warnings node/host.js'
//
// The first way speaks the worker protocol, the second runs one file.
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const v8 = require('node:v8');
const vm = require('node:vm');
const { Worker, receiveMessageOnPort, MessageChannel } = require('node:worker_threads');

v8.setFlagsFromString('--expose-gc');
v8.setFlagsFromString('--allow-natives-syntax');
const gc = vm.runInNewContext('gc');
let IsHTMLDDA;
try {
  IsHTMLDDA = new vm.Script('%GetUndetectable()').runInThisContext();
} catch {
  // Not in this build.
}

// Tests may reject promises on purpose.
process.on('unhandledRejection', () => {});

// ---- agents ----

const AGENT = `
  const { workerData, receiveMessageOnPort } = require('node:worker_threads');
  const { source, port, state } = workerData;
  const flags = new Int32Array(state);
  globalThis.$262 = { agent: {
    receiveBroadcast(callback) {
      const wait = () => {
        const received = receiveMessageOnPort(port);
        if (!received) return setTimeout(wait, 1);
        Atomics.add(flags, 1, 1);
        Atomics.notify(flags, 1);
        callback(received.message.buffer, received.message.value);
      };
      wait();
    },
    report(message) { port.postMessage(String(message)); },
    sleep(ms) { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms); },
    leaving() {},
    monotonicNow() { return performance.timeOrigin + performance.now(); },
  } };
  // A pending Atomics.waitAsync does not keep the thread alive by itself.
  setInterval(() => {}, 1000);
  Atomics.store(flags, 0, 1);
  Atomics.notify(flags, 0);
  require('node:vm').runInThisContext(source);
`;

class Agents {
  list = [];

  start(source) {
    const { port1, port2 } = new MessageChannel();
    const state = new SharedArrayBuffer(8);
    const worker = new Worker(AGENT, {
      eval: true,
      workerData: { source: String(source), port: port2, state },
      transferList: [port2],
    });
    worker.on('error', () => {});
    worker.unref();
    const flags = new Int32Array(state);
    Atomics.wait(flags, 0, 0);
    this.list.push({ worker, port: port1, flags });
  }

  broadcast(buffer, value) {
    for (const { port } of this.list) port.postMessage({ buffer, value });
    for (const { flags } of this.list) {
      Atomics.wait(flags, 1, 0);
      Atomics.store(flags, 1, 0);
    }
  }

  getReport() {
    for (const { port } of this.list) {
      const received = receiveMessageOnPort(port);
      if (received) return received.message;
    }
    return null;
  }

  stop() {
    for (const { worker } of this.list) worker.terminate();
  }
}

// ---- realms ----

function define(object, name, value) {
  Object.defineProperty(object, name, {
    value, writable: true, configurable: true, enumerable: false,
  });
}

class Realm {
  // Keyed by path and type.
  modules = new Map();

  constructor(directory, printed, agents) {
    this.directory = directory;
    this.printed = printed;
    this.agents = agents;
    // An ordinary global object, without the interceptors that make
    // contextified ones deviate from the specification.
    this.global = vm.createContext(vm.constants.DONT_CONTEXTIFY);
    this.SyntaxError = vm.runInContext('SyntaxError', this.global);
    // Defined inside, so that its functions belong to the realm.
    const define262 = vm.runInContext(
      `(function (host) {
        const AbstractModuleSource = typeof WebAssembly === 'object'
          ? Object.getPrototypeOf(WebAssembly.Module) : undefined;
        const $262 = {
          createRealm() { return host.createRealm(); },
          detachArrayBuffer(buffer) { host.detach(buffer); return null; },
          evalScript(source) { return host.evalScript(source); },
          gc() { host.gc(); },
          global: globalThis,
          agent: {
            start(source) { host.agents.start(source); },
            broadcast(buffer, value) { host.agents.broadcast(buffer, value); },
            getReport() { return host.agents.getReport(); },
            sleep(ms) { host.sleep(ms); },
            monotonicNow() { return host.now(); },
          },
        };
        if (AbstractModuleSource?.name === 'AbstractModuleSource') {
          $262.AbstractModuleSource = AbstractModuleSource;
        }
        return { $262, print(message) { host.print(String(message)); } };
      })`,
      this.global,
    );
    const { $262, print } = define262({
      createRealm: () => new Realm(directory, printed, agents).$262,
      detach: (buffer) => ArrayBuffer.prototype.transfer.call(buffer),
      evalScript: (source) => this.run(String(source), 'evalScript'),
      gc,
      agents,
      sleep: (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms),
      now: () => performance.timeOrigin + performance.now(),
      print: (message) => printed.push(message),
    });
    if (IsHTMLDDA) $262.IsHTMLDDA = IsHTMLDDA;
    this.$262 = $262;
    define(this.global, '$262', $262);
    define(this.global, 'print', print);
  }

  // Node compiles in its main realm, and so throws errors of that realm.
  own(error) {
    return error instanceof SyntaxError ? new this.SyntaxError(error.message) : error;
  }

  compile(source, filename) {
    try {
      return new vm.Script(source, {
        filename,
        importModuleDynamically: (specifier, _, attributes) => this.import(specifier, attributes),
      });
    } catch (error) {
      throw this.own(error);
    }
  }

  run(source, filename) {
    return this.compile(source, filename).runInContext(this.global);
  }

  module(file, source, attributes = {}) {
    const type = attributes.type;
    const key = `${type}:${file}`;
    let module = this.modules.get(key);
    if (module) return module;
    source ??= fs.readFileSync(file, 'utf8');
    if (type === 'json') {
      const value = vm.runInContext('JSON.parse', this.global)(source);
      module = new vm.SyntheticModule(['default'], function () {
        this.setExport('default', value);
      }, { identifier: file, context: this.global });
    } else if (type !== undefined) {
      throw new this.SyntaxError(`unsupported module type ${type}`);
    } else {
      module = new vm.SourceTextModule(source, {
        identifier: file,
        context: this.global,
        importModuleDynamically: (specifier, _, attributes) => this.import(specifier, attributes),
      });
    }
    this.modules.set(key, module);
    return module;
  }

  resolve(specifier, attributes) {
    return this.module(path.resolve(this.directory, specifier), undefined, attributes);
  }

  async link(module) {
    // Linking twice at the same time is an error.
    module.linked ??= module.link((specifier, _, extra) =>
      this.resolve(specifier, extra.attributes));
    await module.linked;
  }

  async import(specifier, attributes) {
    try {
      const module = this.resolve(specifier, attributes);
      await this.link(module);
      await module.evaluate();
      return module;
    } catch (error) {
      throw this.own(error);
    }
  }
}

// ---- running a test ----

function describe(error) {
  let name = null;
  let message = null;
  try {
    if (error !== null && typeof error === 'object') {
      name = String(error.constructor.name);
      message = String(error.message);
    } else {
      message = String(error);
    }
  } catch {
    // Such an error is not one that a test expects.
  }
  return { error_name: name, message };
}

const turn = () => new Promise((resolve) => setImmediate(resolve));

// Until a result is printed or nothing is left that could print one.
async function settle(printed) {
  const isResult = (line) => line.startsWith('Test262:AsyncTest');
  const giveUp = performance.now() + 9000;
  while (!printed.some(isResult) && performance.now() < giveUp) await turn();
}

async function runTest(request) {
  const printed = [];
  const agents = new Agents();
  let phase = 'runtime';
  try {
    const realm = new Realm(path.dirname(request.path), printed, agents);
    if (request.includes.some((file) => file.endsWith('/atomicsHelper.js'))) {
      // Its replacement blocks the event loop, which Atomics.waitAsync needs.
      define(realm.global, 'setTimeout', (callback, ms) => { setTimeout(callback, ms); });
    }
    for (const file of request.includes) realm.run(fs.readFileSync(file, 'utf8'), file);
    let source = fs.readFileSync(request.path, 'utf8');
    if (request.strict) source = '"use strict";\n' + source;
    phase = 'parse';
    if (request.kind === 'module') {
      const module = realm.module(request.path, source);
      phase = 'resolution';
      await realm.link(module);
      phase = 'runtime';
      await module.evaluate();
    } else {
      const script = realm.compile(source, request.path);
      phase = 'runtime';
      script.runInContext(realm.global);
    }
    if (request.async) await settle(printed);
    await turn();
    return { outcome: 'ok', error_name: null, message: null, printed };
  } catch (error) {
    return { outcome: phase, ...describe(error), printed };
  } finally {
    agents.stop();
  }
}

// ---- entry points ----

function readExactly(length) {
  const bytes = Buffer.alloc(length);
  for (let at = 0; at < length;) {
    const count = fs.readSync(0, bytes, at, length - at, null);
    if (count === 0) return null;
    at += count;
  }
  return bytes;
}

async function serve() {
  for (;;) {
    const length = readExactly(4);
    if (!length) process.exit(0);
    const request = JSON.parse(readExactly(length.readUInt32LE()).toString());
    const payload = Buffer.from(JSON.stringify(await runTest(request)));
    const frame = Buffer.alloc(4 + payload.length);
    frame.writeUInt32LE(payload.length);
    payload.copy(frame, 4);
    for (let at = 0; at < frame.length;) at += fs.writeSync(1, frame, at);
  }
}

async function runFile(file) {
  const printed = [];
  const agents = new Agents();
  const test = process.env.OPON_TEST262_PATH ?? path.resolve(file);
  const source = fs.readFileSync(file, 'utf8');
  let failed = false;
  try {
    new Realm(path.dirname(test), printed, agents).run(source, test);
    if (source.includes('doneprintHandle.js') || source.includes('function $DONE(')) {
      const isError = (line) => line.startsWith('Test262:ModuleError');
      await Promise.race([
        settle(printed),
        (async () => { while (!printed.some(isError)) await turn(); })(),
      ]);
    } else {
      for (let i = 0; i < 20; i++) await turn();
    }
  } catch (error) {
    failed = true;
    const { error_name, message } = describe(error);
    fs.writeSync(2, `${error_name ?? 'Uncaught'}: ${message}\n`);
  }
  if (printed.length > 0) fs.writeSync(1, printed.join('\n') + '\n');
  process.exit(failed ? 1 : 0);
}

if (process.argv.includes('--test262-worker')) serve();
else runFile(process.argv[2]);
