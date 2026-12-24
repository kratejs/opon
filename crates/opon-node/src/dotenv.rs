//! `.env` files, as `--env-file`, `process.loadEnvFile` and `util.parseEnv`
//! read them.

/// Names and values in order. Lines that make no sense are skipped.
pub fn parse(text: &str) -> Vec<(String, String)> {
    let text = text.replace("\r\n", "\n");
    let mut rest = text.trim();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |name: &str, value: String| {
        let name = name.trim();
        match out.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = value,
            None => out.push((name.to_string(), value)),
        }
    };
    /// What comes after the end of this line.
    fn next_line(text: &str) -> &str {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    }
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.starts_with('#') {
            rest = next_line(rest);
            continue;
        }
        let line_end = rest.find('\n').unwrap_or(rest.len());
        let Some(equals) = rest[..line_end].find('=') else {
            rest = next_line(rest);
            continue;
        };
        let name = rest[..equals].trim();
        let name = name.strip_prefix("export ").unwrap_or(name).trim();
        rest = &rest[equals + 1..];
        if name.is_empty() {
            rest = next_line(rest);
            continue;
        }
        let line = rest.split('\n').next().unwrap_or("");
        let value = line.trim_start();
        let quote = value
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\'' | '`'));
        if let Some(quote) = quote {
            // Up to the next such quote, on whatever line that is.
            let start = line.len() - value.len() + 1;
            if let Some(length) = rest[start..].find(quote) {
                let inside = &rest[start..start + length];
                let value = if quote == '"' {
                    inside.replace("\\n", "\n")
                } else {
                    inside.to_string()
                };
                add(name, value);
                rest = next_line(&rest[start + length + 1..]);
                continue;
            }
        }
        let value = value.split('#').next().unwrap_or("").trim();
        add(name, value.to_string());
        rest = next_line(rest);
    }
    out
}
