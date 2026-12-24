// Describes every object that a program can reach before it makes any: keys in
// their order, attributes, prototypes and which objects are the same one. The
// value of this script is the description, one line for each object.
(() => {
    const names = new Map();
    const queue = [];
    const lines = [];
    const add = (o, name) => {
        if (!names.has(o)) {
            names.set(o, name);
            queue.push(o);
        }
    };
    const show = (v, name) => {
        if (v === null || (typeof v !== "object" && typeof v !== "function")) {
            return typeof v === "string" ? JSON.stringify(v)
                : typeof v === "bigint" ? `${v}n` : Object.is(v, -0) ? "-0" : String(v);
        }
        add(v, name);
        return `<${names.get(v)}>`;
    };
    const proto = Object.getPrototypeOf;
    add(globalThis, "global");
    const roots = {
        ArrayIterator: [][Symbol.iterator](),
        StringIterator: ""[Symbol.iterator](),
        MapIterator: new Map().keys(),
        SetIterator: new Set().keys(),
        RegExpStringIterator: "".matchAll(/a/g),
        IteratorHelper: [].values().map((x) => x),
        WrapForValidIterator: Iterator.from({ next() {} }),
        Generator: (function* () {})(),
        AsyncGenerator: (async function* () {})(),
        generator: function* () {},
        asyncGenerator: async function* () {},
        asyncFunction: async function () {},
        asyncArrow: async () => {},
        regexp: /a/,
        boundFunction: function () {}.bind(),
        sloppyArguments: (function () { return arguments; })(),
        strictArguments: (function () { "use strict"; return arguments; })(),
        promise: (async () => {})(),
        dataView: new DataView(new ArrayBuffer(8)),
    };
    try { null.x; } catch (e) { roots.typeError = proto(e); }
    try { missing; } catch (e) { roots.referenceError = proto(e); }
    try { Function("("); } catch (e) { roots.syntaxError = proto(e); }
    try { [].length = -1; } catch (e) { roots.rangeError = proto(e); }
    for (const [name, o] of Object.entries(roots)) add(o, name);
    for (const primitive of [1, "", true, 1n, Symbol()]) add(proto(primitive), typeof primitive);
    while (queue.length) {
        const o = queue.shift();
        const name = names.get(o);
        const tag = Object.prototype.toString.call(o);
        const kind = `${typeof o} ${tag} ${Object.isExtensible(o) ? "" : "fixed "}`;
        const parts = [`${name}: ${kind}of ${show(proto(o), `${name}.__proto__`)}`];
        for (const key of Reflect.ownKeys(o)) {
            const label = typeof key === "symbol" ? `[${key.description}]` : key;
            const at = `${name}.${label}`;
            const d = Reflect.getOwnPropertyDescriptor(o, key);
            const attributes = (d.writable ? "w" : "") + (d.enumerable ? "e" : "")
                + (d.configurable ? "c" : "");
            const value = "value" in d ? show(d.value, at)
                : `get ${show(d.get, `${at}.get`)} set ${show(d.set, `${at}.set`)}`;
            parts.push(`${label} ${attributes} ${value}`);
        }
        lines.push(parts.join(" | "));
    }
    return lines.join("\n");
})()
