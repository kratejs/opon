import { defineConfig, docs, sitemap } from "@krate/core";
import { baseDocsTheme } from "@krate/base-docs-theme";
import { docsSidebar } from "./docs-sidebar";

// Replace with the address the site gets.
const baseUrl = "https://opon.kratejs.com";
const repo = "https://github.com/kratejs/opon";

export default defineConfig({
  entry: "src/pages/index.tsx",
  outDir: "dist",
  pagesDir: "src/pages",
  publicDir: "public",
  minify: true,

  viewTransitions: "auto",

  devServer: {
    port: 3000,
    open: false,
  },

  markdown: {
    gfm: true,
    headingAnchors: true,
    admonitions: true,
    codeHighlight: true,
  },

  site: {
    url: baseUrl,
    name: "Opon",
    icon: "/logo.svg",
    description: "A JavaScript and TypeScript engine in Rust. Embed it in a program or run scripts with it.",
    image: baseUrl + "/og.png",
    titleTemplate: "%s | Opon",
    themeColor: "#0a0a0a",
    locale: "en",
  },

  checks: {
    a11y: "error",
    seo: "error",
    perf: "warning",
    failOn: "error",
  },

  plugins: [
    sitemap({ baseUrl, changeFreq: "weekly", priority: "0.8" }),
    { name: "robots", options: { allow: "/" } },
    {
      name: "llms",
      options: {
        baseUrl,
        contentDir: "src/content/docs",
        title: "Opon",
        description: "Opon is a JavaScript and TypeScript engine written in Rust, for embedding in Rust programs and for running scripts from the command line. These are its docs.",
      },
    },
    docs({
      contentDir: "src/content/docs",
      title: "Opon Docs",
      theme: baseDocsTheme({
        // docs-reader.js has a menu with this.
        copyPage: false,
        readerAssets: { script: "/docs-reader.js", style: "/docs-reader.css" },
        wordmark: { light: "/wordmark-light.svg", dark: "/wordmark-dark.svg", label: "Docs", homeLabel: "Opon home" },
        sectionTabs: { rootLabel: "Engine", sectionLabel: "Embedding", slug: "embedding" },
        feedback: { repo: "kratejs/opon", label: "Was this page helpful?" },
      }),
      editLink: { pattern: repo + "/blob/main/website/:path" },
      sidebar: docsSidebar,
      toc: true,
      pagination: true,
      search: {
        enabled: true,
        engine: "pagefind",
        maxResults: 8,
        placeholder: "Search the docs",
        hotkey: "mod+k",
      },
      links: [{ icon: "lucide:github", url: repo, name: "GitHub" }],
    }),
  ],
});
