import "../styles/site.css";
import { SiteHeader, SiteFooter, ThemeToggle, ThemePrePaint } from "@krate/base-docs-theme/shell";
import { DocsSearch } from "@krate/base-docs-theme/search";

const repo = "https://github.com/kratejs/opon";

const site = {
  brand: { text: "Opon", href: "/", logoUrl: "/logo.svg" },
  nav: [
    { label: "Docs", href: "/docs/" },
    { label: "Embedding", href: "/docs/embedding/" },
    { label: "Benchmarks", href: "/docs/performance/" },
    { label: "Krate", href: "https://kratejs.com", external: true },
  ],
  social: [{ icon: "lucide:github", url: repo, name: "GitHub" }],
  footerBrand: {
    tagline: "JavaScript and TypeScript, in pure Rust.",
  },
  footerNote: "© 2026 kratejs",
  footerLicense: "Apache-2.0 · Built with Krate",
  footerColumns: [
    {
      title: "Docs",
      links: [
        { label: "Installation", href: "/docs/installation/" },
        { label: "Embed in Rust", href: "/docs/embedding/getting-started/" },
        { label: "How Opon works", href: "/docs/core-concepts/" },
      ],
    },
    {
      title: "Reference",
      links: [
        { label: "Command line", href: "/docs/reference/cli/" },
        { label: "Standard library", href: "/docs/std/" },
        { label: "Cargo features", href: "/docs/embedding/features/" },
      ],
    },
    {
      title: "Project",
      links: [
        { label: "GitHub", href: repo, external: true },
        { label: "Contributing", href: "/docs/contributing/" },
        { label: "Krate", href: "https://kratejs.com", external: true },
      ],
    },
  ],
};

export default function SiteLayout(props: { children: any }) {
  return (
    <div class="site-shell">
      <ThemePrePaint />
      <Head>
        <link rel="icon" href="/logo.svg" type="image/svg+xml" />
        <link rel="manifest" href="/site.webmanifest" />
      </Head>
      <a class="skip-link" href="#main">
        Skip to content
      </a>
      <SiteHeader site={site}>
        <DocsSearch placeholder="Search docs" />
        <ThemeToggle />
      </SiteHeader>
      <main id="main">{props.children}</main>
      <SiteFooter site={site} />
    </div>
  );
}
