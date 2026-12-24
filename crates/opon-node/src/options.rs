//! The options of the command line and of `NODE_OPTIONS`, as Node reads them,
//! and the `options` binding.

use crate::env::env;
use crate::support::{Binding, methods, set, set_number, set_string};
use crate::tables::{ALIASES, CONFIG_FILE_OPTIONS, OPTIONS, OptionInfo, OptionKind, V8_OPTIONS};
use opon_syntax::names::FxHashMap;
use opon_vm::{Args, Object, Result, Runtime, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum OptionValue {
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<String>),
    HostPort(String, u16),
}

/// Exit code for a wrong command line.
pub const INVALID: i32 = 9;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Only what was set.
    values: FxHashMap<&'static str, OptionValue>,
    /// V8's options, without the dashes, with their values.
    pub v8: Vec<(String, Option<String>)>,
    /// Options that only this command has.
    pub own: Own,
    /// `argv[0]` as it was given.
    pub program: String,
    /// What came before the script: `process.execArgv`.
    pub exec_args: Vec<String>,
    /// The script and its arguments.
    pub args: Vec<String>,
}

/// Options that Node does not have.
#[derive(Clone, Debug, Default)]
pub struct Own {
    /// `--no-jit`
    pub no_jit: bool,
    /// `--compile FILE`: makes an executable of a program.
    pub compile: Option<String>,
    /// `--out FILE`: where that goes.
    pub out: Option<String>,
}

fn info(name: &str) -> Option<&'static OptionInfo> {
    OPTIONS.iter().find(|o| o.name == name)
}

impl Options {
    /// The value of an option of the table.
    pub fn get(&self, name: &str) -> OptionValue {
        if let Some(value) = self.values.get(name) {
            return value.clone();
        }
        let Some(info) = info(name) else {
            panic!("there is no option {name}")
        };
        default_of(info)
    }
    pub fn flag(&self, name: &str) -> bool {
        matches!(self.get(name), OptionValue::Bool(true))
    }
    pub fn text(&self, name: &str) -> String {
        match self.get(name) {
            OptionValue::Text(text) => text,
            _ => String::new(),
        }
    }
    pub fn number(&self, name: &str) -> f64 {
        match self.get(name) {
            OptionValue::Number(n) => n,
            _ => 0.0,
        }
    }
    pub fn list(&self, name: &str) -> Vec<String> {
        match self.get(name) {
            OptionValue::List(list) => list,
            _ => Vec::new(),
        }
    }
    pub fn is_set(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
    pub fn set(&mut self, name: &str, value: OptionValue) {
        let name = info(name).expect("an option of the table").name;
        self.values.insert(name, value);
    }
    /// Whether one of V8's boolean options is on.
    pub fn v8_flag(&self, name: &str) -> bool {
        let off = format!("no-{name}");
        let last = self.v8.iter().rev().find(|(n, _)| n == name || *n == off);
        last.is_some_and(|(n, value)| n == name && value.as_deref() != Some("false"))
    }
    pub fn v8_value(&self, name: &str) -> Option<&str> {
        self.v8
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .and_then(|(_, value)| value.as_deref())
    }

    // --- Reading ----------------------------------------------------------------------

    /// Reads a command line, whose first word is the program.
    pub fn parse(
        words: Vec<String>,
        node_options: Option<&str>,
    ) -> std::result::Result<Options, String> {
        let mut options = Options::default();
        if let Some(text) = node_options {
            let words = split_node_options(text)?;
            let rest = options.read(&words, true)?;
            if let Some(word) = words.get(rest) {
                return Err(format!("{word} is not allowed in NODE_OPTIONS"));
            }
        }
        let mut words = words.into_iter();
        options.program = words.next().unwrap_or_else(|| "node".into());
        let words: Vec<String> = words.collect();
        let rest = options.read(&words, false)?;
        options.exec_args = words[..rest].to_vec();
        options.args = words[rest..].to_vec();
        if options.args.first().is_some_and(|a| a == "--") {
            options.args.remove(0);
            options.exec_args.push("--".into());
        }
        options.imply();
        options.check()?;
        Ok(options)
    }

    /// Reads options up to the first word that is none. Returns its index.
    pub fn read(&mut self, words: &[String], from_env: bool) -> std::result::Result<usize, String> {
        // Aliases put words in front of the rest.
        let mut pending: Vec<String> = Vec::new();
        let mut i = 0;
        loop {
            let from_alias = !pending.is_empty();
            let Some(word) = pending.pop().or_else(|| words.get(i).cloned()) else {
                return Ok(i);
            };
            if !from_alias {
                if !word.starts_with('-') || word == "-" || word == "--" {
                    return Ok(i);
                }
                i += 1;
            }
            if word == "--" {
                return Ok(i);
            }
            let given = word.clone();
            let (mut name, mut value) = match word.split_once('=') {
                Some((name, value)) if word.starts_with("--") => {
                    (name.to_string(), Some(value.to_string()))
                }
                _ => (word, None),
            };
            // Underscores are as good as dashes.
            if name.starts_with("--") {
                name = format!("--{}", name[2..].replace('_', "-"));
            }
            if !from_env && self.read_own(&name, value.as_deref(), words, &mut i)? {
                continue;
            }
            // Other spellings.
            let next_is_value = pending
                .last()
                .or(words.get(i))
                .is_some_and(|next| !next.starts_with('-') || next == "-");
            let alias = ALIASES
                .iter()
                .find(|(alias, _)| match alias.strip_suffix(" <arg>") {
                    Some(alias) => alias == name && value.is_none() && next_is_value,
                    None => match alias.strip_suffix('=') {
                        Some(alias) => alias == name && value.is_some(),
                        None => *alias == name,
                    },
                });
            let is_same = |to: &[&str]| to.first().is_some_and(|first| *first == name);
            if let Some((_, to)) =
                alias.filter(|(_, to)| !(from_alias && is_same(to)) && !is_same(to))
            {
                let mut to: Vec<String> = to.iter().map(|s| s.to_string()).collect();
                if let Some(value) = value {
                    to[0].push('=');
                    to[0].push_str(&value);
                }
                pending.extend(to.into_iter().rev());
                continue;
            }
            // `--print` alone or before `--eval` takes no value, but the
            // alias `-p code` made it `-pe code`.
            let (found, negated) = match info(&name) {
                Some(found) => (Some(found), false),
                None => match name.strip_prefix("--no-") {
                    Some(rest) => (info(&format!("--{rest}")), true),
                    None => (None, false),
                },
            };
            let Some(found) = found.filter(|f| f.kind != OptionKind::V8) else {
                self.read_v8(&name, value, &given, words, &mut i, from_env)?;
                continue;
            };
            if from_env && !found.in_env {
                return Err(format!("{given} is not allowed in NODE_OPTIONS"));
            }
            if negated && !matches!(found.kind, OptionKind::Boolean | OptionKind::NoOp) {
                return Err(format!(
                    "{given} is an invalid negation because it is not a boolean option"
                ));
            }
            if matches!(found.kind, OptionKind::Boolean | OptionKind::NoOp) {
                if value.is_some() && found.kind == OptionKind::Boolean {
                    return Err(format!("{given}: {name} does not take an argument"));
                }
                if found.kind == OptionKind::Boolean {
                    self.values.insert(found.name, OptionValue::Bool(!negated));
                }
                continue;
            }
            let text = match value.take() {
                Some(text) if text.is_empty() && !given.ends_with('=') => String::new(),
                Some(text) => {
                    if text.is_empty() {
                        return Err(format!("{given} requires an argument"));
                    }
                    text
                }
                None => {
                    let next = pending.pop().or_else(|| {
                        let next = words.get(i).cloned();
                        i += next.is_some() as usize;
                        next
                    });
                    match next {
                        Some(next) if next == "-" || !next.starts_with('-') => next,
                        // `\-x` stands for a value that starts with a dash.
                        _ => return Err(format!("{given} requires an argument")),
                    }
                }
            };
            let text = text
                .strip_prefix("\\-")
                .map_or(text.clone(), |rest| format!("-{rest}"));
            self.store(found, text, &given)?;
        }
    }

    /// Reads an option that Node does not have. Returns whether it is one.
    fn read_own(
        &mut self,
        name: &str,
        value: Option<&str>,
        words: &[String],
        i: &mut usize,
    ) -> std::result::Result<bool, String> {
        if name == "--no-jit" {
            self.own.no_jit = true;
            return Ok(true);
        }
        let place = match name {
            "--compile" => &mut self.own.compile,
            "--out" => &mut self.own.out,
            _ => return Ok(false),
        };
        let value = match value {
            Some(value) => value.to_string(),
            None => {
                *i += 1;
                words
                    .get(*i - 1)
                    .cloned()
                    .ok_or_else(|| format!("{name} requires an argument"))?
            }
        };
        *place = Some(value);
        Ok(true)
    }

    fn store(
        &mut self,
        found: &'static OptionInfo,
        text: String,
        given: &str,
    ) -> std::result::Result<(), String> {
        let value = match found.kind {
            OptionKind::Integer | OptionKind::UInteger => {
                // As `strtoll`: what follows a number is ignored.
                let digits: String = text
                    .chars()
                    .enumerate()
                    .take_while(|(i, c)| c.is_ascii_digit() || *i == 0 && *c == '-')
                    .map(|(_, c)| c)
                    .collect();
                OptionValue::Number(digits.parse().unwrap_or(0.0))
            }
            OptionKind::StringList => {
                let mut list = match self.values.get(found.name) {
                    Some(OptionValue::List(list)) => list.clone(),
                    _ => Vec::new(),
                };
                list.push(text);
                OptionValue::List(list)
            }
            OptionKind::HostPort => {
                let OptionValue::HostPort(host, port) = self.get(found.name) else {
                    unreachable!()
                };
                let is_port = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                let (new_host, new_port) = match text.rsplit_once(':') {
                    _ if is_port => (host, text.clone()),
                    Some((h, p)) => (h.trim_matches(['[', ']']).to_string(), p.to_string()),
                    None => (text.clone(), port.to_string()),
                };
                match new_port.parse::<u16>() {
                    Ok(port) if port == 0 || port >= 1024 => OptionValue::HostPort(new_host, port),
                    _ => return Err(format!("{given} must be 0 or in range 1024 to 65535.")),
                }
            }
            _ => OptionValue::Text(text),
        };
        self.values.insert(found.name, value);
        Ok(())
    }

    fn read_v8(
        &mut self,
        name: &str,
        value: Option<String>,
        given: &str,
        words: &[String],
        i: &mut usize,
        from_env: bool,
    ) -> std::result::Result<(), String> {
        let bare = name.trim_start_matches('-');
        let positive = bare.strip_prefix("no-").unwrap_or(bare);
        let known = |n: &str| {
            V8_OPTIONS
                .binary_search_by(|o| o.0.cmp(n))
                .ok()
                .map(|i| V8_OPTIONS[i].1)
        };
        let (name, takes_value) = match (known(bare), known(positive)) {
            (Some(takes), _) => (bare, takes),
            (None, Some(false)) => (bare, false),
            _ if info(name).is_some_and(|o| o.kind == OptionKind::V8) => (bare, false),
            _ => return Err(format!("bad option: {given}")),
        };
        if from_env && !info(&format!("--{positive}")).is_some_and(|o| o.in_env) {
            return Err(format!("{given} is not allowed in NODE_OPTIONS"));
        }
        let value = match value {
            None if takes_value => {
                let next = words.get(*i).cloned();
                *i += next.is_some() as usize;
                next
            }
            value => value,
        };
        self.v8.push((name.to_string(), value));
        Ok(())
    }

    /// Options that turn on others.
    fn imply(&mut self) {
        const IMPLIED: &[(&str, &str)] = &[
            ("--eval", "[has_eval_string]"),
            ("--env-file", "[has_env_file_string]"),
            ("--env-file-if-exists", "[has_env_file_string]"),
            ("--test-random-seed", "[has_test_random_seed]"),
            ("--build-snapshot-config", "--build-snapshot"),
            ("--watch-path", "--watch"),
            ("--report-signal", "--report-on-signal"),
        ];
        const IMPLIED_BY_FLAG: &[(&str, &str)] = &[
            ("--experimental-transform-types", "--strip-types"),
            ("--experimental-transform-types", "--enable-source-maps"),
            ("--trace-env-js-stack", "--trace-env"),
            ("--trace-env-native-stack", "--trace-env"),
            ("--inspect-brk", "--inspect"),
            ("--inspect-brk-node", "--inspect"),
            ("--inspect-wait", "--inspect"),
            ("--force-fips", "--enable-fips"),
        ];
        for (from, to) in IMPLIED {
            if self.is_set(from) && info(to).is_some() && !self.is_set(to) {
                self.set(to, OptionValue::Bool(true));
            }
        }
        for (from, to) in IMPLIED_BY_FLAG {
            if self.flag(from) && !self.is_set(to) {
                self.set(to, OptionValue::Bool(true));
            }
        }
    }

    fn check(&self) -> std::result::Result<(), String> {
        let error = |text: &str| Err(text.to_string());
        if self.flag("--check") && (self.is_set("--eval") || self.flag("--interactive")) {
            return error("either --check or --eval can be used, not both");
        }
        let one_of = |name: &str, allowed: &[&str]| {
            !self.is_set(name) || allowed.contains(&&*self.text(name))
        };
        if !one_of(
            "--input-type",
            &[
                "commonjs",
                "module",
                "commonjs-typescript",
                "module-typescript",
            ],
        ) {
            return error(
                "--input-type must be \"module\",\"commonjs\", \"module-typescript\" or \"commonjs-typescript\"",
            );
        }
        if !one_of(
            "--unhandled-rejections",
            &["warn-with-error-code", "throw", "strict", "warn", "none"],
        ) {
            return error("invalid value for --unhandled-rejections");
        }
        if !one_of("--trace-require-module", &["all", "no-node-modules", ""]) {
            return error("invalid value for --trace-require-module");
        }
        if !one_of("--test-isolation", &["process", "none"]) {
            return error("invalid value for --test-isolation");
        }
        if self.flag("--watch") {
            for (name, set) in [
                ("--check", self.flag("--check")),
                ("--eval", self.is_set("--eval")),
                ("--interactive", self.flag("--interactive")),
            ] {
                if set {
                    return Err(format!("either --watch or {name} can be used, not both"));
                }
            }
        }
        if self.is_set("--heapsnapshot-near-heap-limit")
            && self.number("--heapsnapshot-near-heap-limit") < 0.0
        {
            return error("--heapsnapshot-near-heap-limit must not be negative");
        }
        Ok(())
    }
}

fn default_of(info: &OptionInfo) -> OptionValue {
    match info.kind {
        OptionKind::Boolean | OptionKind::NoOp | OptionKind::V8 => {
            OptionValue::Bool(info.default_is_true)
        }
        OptionKind::Integer | OptionKind::UInteger => {
            OptionValue::Number(info.default.parse().unwrap_or(0.0))
        }
        OptionKind::String => OptionValue::Text(info.default.to_string()),
        OptionKind::HostPort => {
            let (host, port) = info.default.rsplit_once(':').unwrap_or(("", "0"));
            OptionValue::HostPort(host.into(), port.parse().unwrap_or(0))
        }
        OptionKind::StringList => OptionValue::List(Vec::new()),
    }
}

/// Words as a shell would split them: with double quotes and backslashes.
fn split_node_options(text: &str) -> std::result::Result<Vec<String>, String> {
    let (mut words, mut word, mut in_word, mut quoted) = (Vec::new(), String::new(), false, false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => match chars.next() {
                Some(c) => word.push(c),
                None => return Err("invalid value for NODE_OPTIONS (invalid escape)".into()),
            },
            ' ' if !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                }
                in_word = false;
                continue;
            }
            '"' => quoted = !quoted,
            c => word.push(c),
        }
        in_word = true;
    }
    if quoted {
        return Err("invalid value for NODE_OPTIONS (unterminated string)".into());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

// ---------------------------------------------------------------------------
// The binding

pub static BINDING: Binding = Binding {
    name: "options",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("getCLIOptionsValues", get_values),
            ("getCLIOptionsInfo", get_info),
            ("getOptionsAsFlags", get_as_flags),
            ("getEmbedderOptions", |rt, _| {
                let options = rt.new_object_with_proto(None);
                let no_globals = env(rt).options.flag("--global-search-paths");
                for (name, value) in [
                    ("shouldNotRegisterESMLoader", false),
                    ("noGlobalSearchPaths", !no_globals),
                    ("noBrowserGlobals", false),
                    ("hasEmbedderPreload", false),
                ] {
                    set(rt, options, name, value.into());
                }
                Ok(options.into())
            }),
            ("getEnvOptionsInputType", |rt, _| {
                let map = crate::support::construct_global(rt, "Map", &[])?;
                for name in CONFIG_FILE_OPTIONS {
                    if let Some(info) = info(name) {
                        add_input_type(rt, map, info)?;
                    }
                }
                Ok(map.into())
            }),
            ("getNamespaceOptionsInputType", |rt, _| {
                let map = crate::support::construct_global(rt, "Map", &[])?;
                for namespace in ["permission", "watch", "test"] {
                    let list = crate::support::construct_global(rt, "Map", &[])?;
                    for info in OPTIONS.iter().filter(|o| o.namespace == namespace) {
                        add_input_type(rt, list, info)?;
                    }
                    let key = rt.string_value(namespace);
                    crate::support::call_method(rt, map, "set", &[key, list.into()])?;
                }
                Ok(map.into())
            }),
        ],
    );
    let settings = rt.new_object_with_proto(None);
    set_number(rt, settings, "kAllowedInEnvvar", 0.0);
    set_number(rt, settings, "kDisallowedInEnvvar", 1.0);
    set(rt, target, "envSettings", settings.into());
    let types = rt.new_object_with_proto(None);
    let names = [
        "kNoOp",
        "kV8Option",
        "kBoolean",
        "kInteger",
        "kUInteger",
        "kString",
        "kHostPort",
        "kStringList",
    ];
    for (i, name) in names.iter().enumerate() {
        set_number(rt, types, name, i as f64);
    }
    set(rt, target, "types", types.into());
    Ok(())
}

fn to_value(rt: &mut Runtime, value: &OptionValue) -> Value {
    match value {
        OptionValue::Bool(b) => (*b).into(),
        OptionValue::Number(n) => Value::number(*n),
        OptionValue::Text(text) => rt.string_value(text),
        OptionValue::List(list) => {
            let array = rt.new_array();
            for item in list {
                let item = rt.string_value(item);
                crate::support::push(rt, array, item);
            }
            array.into()
        }
        OptionValue::HostPort(host, port) => {
            let object = rt.new_object();
            set_string(rt, object, "host", host);
            set(rt, object, "port", (*port as i32).into());
            object.into()
        }
    }
}

/// Every option by name; booleans also as `--no-...`.
fn get_values(rt: &mut Runtime, _: &Args) -> Result {
    let env = env(rt);
    let values = rt.new_object_with_proto(None);
    for option in OPTIONS {
        if matches!(option.kind, OptionKind::NoOp | OptionKind::V8) {
            continue;
        }
        let value = env.options.get(option.name);
        if let OptionValue::Bool(on) = value
            && let Some(name) = option.name.strip_prefix("--")
        {
            set(rt, values, &format!("--no-{name}"), (!on).into());
        }
        let value = to_value(rt, &value);
        set(rt, values, option.name, value);
    }
    // The one option of V8 that Node itself looks at.
    let limit = env
        .options
        .v8_value("stack-trace-limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    set_number(rt, values, "--stack-trace-limit", limit);
    for name in ["--abort-on-uncaught-exception", "--expose-gc"] {
        set(rt, values, name, env.options.v8_flag(&name[2..]).into());
    }
    Ok(values.into())
}

fn get_info(rt: &mut Runtime, _: &Args) -> Result {
    let options = crate::support::construct_global(rt, "Map", &[])?;
    for option in OPTIONS {
        let entry = rt.new_object_with_proto(None);
        set_string(rt, entry, "helpText", option.help);
        set(rt, entry, "envVarSettings", (!option.in_env as i32).into());
        set(rt, entry, "type", (option.kind as i32).into());
        set(rt, entry, "defaultIsTrue", option.default_is_true.into());
        let name = rt.string_value(option.name);
        crate::support::call_method(rt, options, "set", &[name, entry.into()])?;
    }
    let aliases = crate::support::construct_global(rt, "Map", &[])?;
    for (name, to) in ALIASES {
        let list = OptionValue::List(to.iter().map(|s| s.to_string()).collect());
        let list = to_value(rt, &list);
        let name = rt.string_value(name);
        crate::support::call_method(rt, aliases, "set", &[name, list])?;
    }
    let info = rt.new_object_with_proto(None);
    set(rt, info, "options", options.into());
    set(rt, info, "aliases", aliases.into());
    Ok(info.into())
}

fn get_as_flags(rt: &mut Runtime, _: &Args) -> Result {
    let env = env(rt);
    let mut flags = Vec::new();
    for option in OPTIONS.iter().filter(|o| o.name.starts_with("--")) {
        match env.options.values.get(option.name) {
            Some(OptionValue::Bool(true)) => flags.push(option.name.to_string()),
            Some(OptionValue::Bool(false)) if option.default_is_true => {
                flags.push(format!("--no-{}", &option.name[2..]));
            }
            Some(OptionValue::Number(n)) => flags.push(format!("{}={n}", option.name)),
            Some(OptionValue::Text(text)) if !text.is_empty() => {
                flags.push(format!("{}={text}", option.name));
            }
            Some(OptionValue::List(list)) => {
                flags.extend(list.iter().map(|text| format!("{}={text}", option.name)));
            }
            Some(OptionValue::HostPort(host, port)) => {
                flags.push(format!("{}={host}:{port}", option.name))
            }
            _ => {}
        }
    }
    let list = OptionValue::List(flags);
    Ok(to_value(rt, &list))
}

fn add_input_type(rt: &mut Runtime, map: Object, info: &OptionInfo) -> Result<()> {
    let kind = match info.kind {
        OptionKind::Integer | OptionKind::UInteger | OptionKind::HostPort => "number",
        OptionKind::String => "string",
        OptionKind::StringList => "array",
        _ => "boolean",
    };
    let entry = rt.new_object();
    set_string(rt, entry, "type", kind);
    set_string(rt, entry, "description", info.help);
    let name = rt.string_value(info.name);
    crate::support::call_method(rt, map, "set", &[name, entry.into()]).map(drop)
}
