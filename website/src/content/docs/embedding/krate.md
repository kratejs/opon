---
title: Opon in Krate
description: Where the web framework Krate runs JavaScript with Opon, and how to turn it on for server code.
---

# Opon in Krate

[Krate](https://kratejs.com) is a web framework: you write React components, and it builds HTML pages, servers and
desktop apps. Krate is written in Rust and needs to run JavaScript in many places. From version 0.7 it does that with
Opon, so no Node process is needed for them.

| Where | What runs in Opon | Setting |
|---|---|---|
| Builds | `krate.config.ts`, plugins, checks, `generateStaticParams` | always |
| [Servers](/docs/embedding/krate-server/) | API routes, middleware, pages rendered per request | `ssr.*Runtime: "opon"` |
| [Desktop apps](/docs/embedding/krate-native/) | TypeScript host code | the default |

These docs are a Krate site, so Opon read their configuration, too.

## Try it

```sh
npx create-krate-app@beta my-app
cd my-app
npm run dev
```

`krate.config.ts` is TypeScript with imports. Krate resolves the imports, Opon runs the result.

## What Krate adds

Opon has the language. Everything else that scripts see comes from Krate: `fetch`, `Request` and `Response`, Web
Crypto, `Buffer` and parts of Node's modules on the server, read-only files in config files. What exactly depends on the place. Krate's docs
[list all of it](https://kratejs.com/docs/reference/api-runtime-compat/).

This is what [embedding](/docs/embedding/) looks like in a large program. Each part of Krate picks its own features and
limits:

| Part | Features of the crate | Limits by default |
|---|---|---|
| Config files | `intl`, `loader` | 128 MB, 30 seconds |
| Server | `intl`, `jit`, `loader` | 256 MB for each engine, 10 seconds without a pause |
| Desktop apps | `jit` | 256 MB, less with a smaller memory profile |

`KRATE_JS_MEMORY_MB` and `KRATE_JS_TIMEOUT` change the limits of config files and servers.

:::note
This describes Krate 0.7, which is in beta. The stable version 0.6 doesn't use Opon.
:::
