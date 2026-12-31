---
title: Krate Server Code
description: Run a Krate site's API routes, middleware and pages with Opon, inside the server.
---

# Krate Server Code

By default Krate starts Node for server code. With Opon it runs inside Krate's own server, so the machine needs no Node
at all.

## Turn it on

```ts no-check
// krate.config.ts
import { defineConfig } from "@krate/core";

export default defineConfig({
  ssr: {
    apiRuntime: "opon",        // API routes
    middlewareRuntime: "opon", // src/middleware.ts
    ssrRuntime: "opon",        // pages rendered per request, server actions
  },
});
```

Each line works alone. Build again after a change.

## Write a route

Nothing about the route is special:

```ts no-check
// src/api/hello.ts
export function GET(request: Request) {
  const name = new URL(request.url).searchParams.get("name") ?? "world";
  return Response.json({ message: `Hello, ${name}!` });
}
```

```sh
npx krate build
npx krate start
```

## Keep some code on Node

Opon has no `node:fs`, no sockets and no native addons. Krate finds imports that can't work while it
builds, and stops with the error `KR7160`. One line in the file sends it to Node:

```ts no-check
export const runtime = "nodejs";
```

Node then starts for that code only.

## Which one to choose

| Choose Opon for | Choose Node for |
|---|---|
| a site that is one program without anything else to install | packages that need Node's modules or native addons |
| small containers | database drivers that open sockets |
| routes that answer with JSON or little HTML | pages that render a lot of HTML per request |

In [Krate's benchmarks](https://kratejs.com/docs/guides/benchmarks/) of 29 December 2026, a small JSON route answered 51,453 requests per
second with Opon and 15,513 with one Node process, on the same laptop. A page rendered per request reached 18,651 and 15,098.

## Several engines

Krate starts more engines when all are busy, each on a thread of its own. They don't share memory: a variable at the top of
a module exists once for each engine. Keep anything that must be shared in a database.

[Krate's docs](https://kratejs.com/docs/features/api-routes/) have all settings and the full list of what routes can use.
