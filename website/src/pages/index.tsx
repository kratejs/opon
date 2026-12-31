import "../styles/home.css";

const program = `use opon::{Context, Function, Runtime};

fn main() -> opon::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(64 << 20);

    Context::full(&runtime)?.with(|ctx| {
        let price = Function::new(ctx.clone(), |id: String| {
            if id == "tea" { 4.5 } else { 7.0 }
        })?;
        ctx.globals().set("price", price)?;

        let rule = include_str!("rule.ts");
        let total: f64 = ctx.eval_typescript(rule)?;
        println!("{total}");
        Ok(())
    })
}`;

const script = `declare function price(id: string): number;

interface Item {
  id: string;
  count: number;
}

const cart: Item[] = [
  { id: "tea", count: 2 },
  { id: "cake", count: 1 },
];
cart.reduce((sum, item) =>
  sum + price(item.id) * item.count, 0);`;

// Measured on 24 December 2026. See the page about benchmarks.
const charts = [
  {
    title: "300 small tests, mean time",
    unit: "",
    digits: 2,
    rows: [["Opon", 0.93], ["Node", 1], ["Bun", 0.7]],
  },
  {
    title: "Start of an empty program",
    unit: " ms",
    digits: 1,
    rows: [["Opon", 2.8], ["Node", 45.7], ["Bun", 9.0]],
  },
  {
    title: "Memory for many objects",
    unit: " MB",
    digits: 0,
    rows: [["Opon", 23], ["Node", 79], ["Bun", 48]],
  },
  {
    title: "Size of the program",
    unit: " MB",
    digits: 1,
    rows: [["Opon", 29.6], ["Node", 108.7], ["Bun", 79.5]],
  },
] as { title: string; unit: string; digits: number; rows: [string, number][] }[];

export default function Home() {
  return (
    <>
      <Head>
        <title>Opon - JavaScript and TypeScript in pure Rust</title>
        <meta
          name="description"
          content="Opon is a JavaScript and TypeScript engine written in Rust. Embed it in your program or run scripts from the command line."
        />
      </Head>
      <div class="home">
        <h1>
          JavaScript,
          <br />
          in pure Rust<span>.</span>
        </h1>
        <p>
          Put a complete JavaScript and TypeScript engine inside your Rust program, or run scripts with it from the
          command line. There is no C code to build.
        </p>
        <div class="actions">
          <a class="btn btn-primary" href="/docs/installation/">
            Get started →
          </a>
          <a class="btn btn-secondary" href="/docs/embedding/">
            Embed in Rust
          </a>
        </div>
        <div class="pair">
          <div>
            <div class="file">main.rs</div>
            <div class="krate-code-block"><SyntaxHighlight lang="rust">{program}</SyntaxHighlight></div>
          </div>
          <div>
            <div class="file">rule.ts</div>
            <div class="krate-code-block"><SyntaxHighlight lang="ts">{script}</SyntaxHighlight></div>
            <div class="prints">
              <div class="file">prints</div>
              <pre tabindex={0}><code>16</code></pre>
            </div>
          </div>
        </div>
        <section>
          <h2>How fast is it?</h2>
          <p>
            About as fast as Node over 300 small tests. It starts sooner and needs less memory than Node and Bun. Large
            programs that Node compiles on several threads still take longer.
          </p>
          <div class="charts">
            {charts.map((chart) => (
              <div>
                <h3>{chart.title}</h3>
                {chart.rows.map(([name, value]) => (
                  <div class={name === "Opon" ? "bar ours" : "bar"}>
                    <span>{name}</span>
                    <i style={"width:" + (100 * value) / Math.max(...chart.rows.map((row) => row[1])) + "%"} />
                    <b>
                      {value.toFixed(chart.digits)}
                      {chart.unit}
                    </b>
                  </div>
                ))}
              </div>
            ))}
          </div>
          <p class="fine">
            Shorter is better. The first chart takes Node as 1. Measured on 24 December 2026 on an AMD EPYC server with
            Node 24.22 and Bun 1.4.{" "}
            <a class="link" href="/docs/performance/">
              All results, also the bad ones →
            </a>
          </p>
        </section>
        <section>
          <h2>What’s inside</h2>
          <div class="parts">
            <div>
              <h3>The whole language</h3>
              <p>
                Opon passes test262, the test suite of the standard, with its interpreter and both compilers. That
                includes <code>Intl</code> and <code>Temporal</code>.
              </p>
              <a class="link" href="/docs/reference/language/">
                Language support →
              </a>
            </div>
            <div>
              <h3>TypeScript as it is</h3>
              <p>Run a .ts file directly. Opon removes the types while it reads the file, so there is no build step.</p>
              <a class="link" href="/docs/core-concepts/typescript/">
                How TypeScript works →
              </a>
            </div>
            <div>
              <h3>Limits for scripts</h3>
              <p>
                Scripts see only what you give them. Set how much memory they get and stop them when they take too long.
              </p>
              <a class="link" href="/docs/embedding/limits/">
                Limits and sandboxing →
              </a>
            </div>
            <div>
              <h3>Six platforms</h3>
              <p>
                The library runs on Linux, macOS and Windows, each on x86-64 and ARM64, and makes machine code on all of
                them.
              </p>
              <a class="link" href="/docs/reference/platforms/">
                Platform support →
              </a>
            </div>
          </div>
        </section>
        <section class="move">
          <div>
            <h2>Already at work in Krate</h2>
            <p>
              The web framework Krate runs config files, server code and desktop apps with Opon. This site is built with
              it.
            </p>
          </div>
          <a class="btn btn-secondary" href="/docs/embedding/krate/">
            Opon in Krate →
          </a>
        </section>
      </div>
    </>
  );
}
