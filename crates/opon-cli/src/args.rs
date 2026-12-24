//! The command line.

const HELP: &str = "\
Usage: opon [options] [file | - [arguments]]

Runs JavaScript and TypeScript. Without a file, starts an interactive session,
or runs what comes in on standard input.

  -e, --eval CODE          run CODE
  -p, --print CODE         run CODE and print its result
  -i, --interactive        start an interactive session, after the file if any
  -m, --module             the program is a module
  -C, --script             the program is a classic script
                           (default: a module or CommonJS, as Node decides)
  -I, --include FILE       run this script first; can be repeated
      --std                make the modules std, os and bjson global variables
      --transform-types    also accept TypeScript's enums and parameter properties
  -c, --compile FILE       compile FILE into an executable, or with -b into bytecode
  -o, --out FILE           where to write that
  -b, --bytecode           write bytecode, which opon runs like a source file
  -s, --strip              leave source text out of what is compiled;
                           twice: positions too
      --exe FILE           the opon executable to put the program into
      --memory-limit N     let the program use N kilobytes (or 64m, 1g, ...)
      --stack-size N       likewise for the stack: how deep calls can go
      --no-jit             do not compile to machine code
  -T, --trace              print every memory allocation
  -d, --dump               print memory statistics at the end
  -q, --quit               start and end at once
  -v, --version            print the version
  -h, --help               print this
";

pub enum Program {
    File(String),
    Stdin,
    Code(String),
    /// Compiled code from this executable.
    Embedded(Vec<u8>),
    Interactive,
    /// Nothing at all, for `--quit`.
    None,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Goal {
    Detect,
    Module,
    Script,
}

pub struct Compile {
    pub file: String,
    pub out: String,
    pub exe: Option<String>,
    pub bytecode: bool,
}

pub struct Options {
    pub program: Program,
    pub goal: Goal,
    pub print: bool,
    pub interactive: bool,
    pub includes: Vec<String>,
    pub std_globals: bool,
    pub transform_types: bool,
    pub memory_limit: Option<usize>,
    pub stack_size: Option<usize>,
    pub jit: bool,
    pub trace: bool,
    pub dump: bool,
    /// 1 leaves the source out, 2 positions too.
    pub strip: u8,
    pub compile: Option<Compile>,
    pub script_args: Vec<String>,
    pub command_line: Vec<String>,
}

impl Options {
    fn new(command_line: Vec<String>) -> Options {
        Options {
            program: Program::None,
            goal: Goal::Detect,
            print: false,
            interactive: false,
            includes: Vec::new(),
            std_globals: false,
            transform_types: false,
            memory_limit: None,
            stack_size: None,
            jit: true,
            trace: false,
            dump: false,
            strip: 0,
            compile: None,
            script_args: Vec::new(),
            command_line,
        }
    }
    /// All arguments belong to the program inside the executable.
    pub fn for_standalone(program: Vec<u8>, command_line: Vec<String>) -> Options {
        Options {
            program: Program::Embedded(program),
            script_args: command_line.clone(),
            ..Options::new(command_line)
        }
    }
}

/// Wrong use: Node's exit code for it.
pub fn fail(message: &str) -> ! {
    eprintln!("opon: {message}");
    std::process::exit(9)
}

fn parse_size(text: &str) -> usize {
    let lower = text.to_ascii_lowercase();
    let digits = lower.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match &lower[digits.len()..] {
        "b" => 1.0,
        "" | "k" => 1024.0,
        "m" => 1024.0 * 1024.0,
        "g" => 1024.0 * 1024.0 * 1024.0,
        _ => fail(&format!(
            "invalid size '{text}': only the suffixes b, k, m and g are known"
        )),
    };
    match digits.parse::<f64>() {
        Ok(n) if n >= 0.0 => (n * unit) as usize,
        _ => fail(&format!("invalid size '{text}'")),
    }
}

/// The long name of a one-letter option.
fn long_name(letter: char) -> Option<&'static str> {
    Some(match letter {
        'h' | '?' => "help",
        'v' => "version",
        'e' => "eval",
        'p' => "print",
        'i' => "interactive",
        'm' => "module",
        'C' => "script",
        'I' => "include",
        'c' => "compile",
        'o' => "out",
        'b' => "bytecode",
        's' => "strip",
        'T' => "trace",
        'd' => "dump",
        'q' => "quit",
        _ => return None,
    })
}

pub fn parse(command_line: Vec<String>) -> Options {
    let mut options = Options::new(command_line.clone());
    let mut rest = command_line.into_iter().skip(1).peekable();
    let (mut code, mut quit) = (None, false);
    let (mut compile, mut out, mut exe, mut bytecode) = (None, None, None, false);
    while let Some(argument) = rest.next_if(|a| a.starts_with('-') && a != "-") {
        if argument == "--" {
            break;
        }
        // Names, and a value that is part of the same argument.
        let mut names = Vec::new();
        let mut attached = None;
        if let Some(long) = argument.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (long, None),
            };
            attached = value;
            names.push(name.to_string());
        } else {
            for (at, letter) in argument.char_indices().skip(1) {
                let Some(name) = long_name(letter) else {
                    fail(&format!("bad option: -{letter}"));
                };
                names.push(name.to_string());
                let takes_value = matches!(name, "eval" | "print" | "include" | "compile" | "out");
                let after = &argument[at + letter.len_utf8()..];
                // `-pe` is `-p -e`, as in Node; else `-e1+1` has its value.
                if takes_value && !after.is_empty() && !(name == "print" && after == "e") {
                    attached = Some(after.to_string());
                    break;
                }
            }
        }
        for name in names {
            let mut value = || match attached.take().or_else(|| rest.next()) {
                Some(value) => value,
                None => fail(&format!("--{name} requires an argument")),
            };
            match &*name {
                "help" => {
                    print!("{HELP}");
                    std::process::exit(0);
                }
                "version" => {
                    println!("v{}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "eval" => code = Some(value()),
                "print" => {
                    options.print = true;
                    // The code may be that of `-e`.
                    if attached.is_some() || code.is_none() && !argument.ends_with('e') {
                        code = Some(attached.take().or_else(|| rest.next()).unwrap_or_default());
                    }
                }
                "interactive" => options.interactive = true,
                "module" => options.goal = Goal::Module,
                "script" => options.goal = Goal::Script,
                "include" => options.includes.push(value()),
                "std" => options.std_globals = true,
                "transform-types" | "experimental-transform-types" => {
                    options.transform_types = true
                }
                "memory-limit" => options.memory_limit = Some(parse_size(&value())),
                "stack-size" => options.stack_size = Some(parse_size(&value())),
                "no-jit" => options.jit = false,
                "trace" => options.trace = true,
                "dump" => options.dump = true,
                "quit" => quit = true,
                "compile" => compile = Some(value()),
                "out" => out = Some(value()),
                "exe" => exe = Some(value()),
                "bytecode" => bytecode = true,
                "strip" => options.strip += 1,
                _ => fail(&format!("bad option: {argument}")),
            }
        }
    }
    if let Some(file) = compile {
        let Some(out) = out else {
            fail("--compile requires --out")
        };
        options.compile = Some(Compile {
            file,
            out,
            exe,
            bytecode,
        });
        return options;
    }
    if quit {
        return options;
    }
    options.program = if let Some(code) = code {
        options.script_args = rest.collect();
        Program::Code(code)
    } else {
        options.script_args = rest.collect();
        match options.script_args.first().map(String::as_str) {
            Some("-") => Program::Stdin,
            Some(file) => Program::File(file.to_string()),
            None if options.interactive => Program::Interactive,
            // SAFETY: a plain number.
            None if unsafe { libc::isatty(0) } == 1 => Program::Interactive,
            None => Program::Stdin,
        }
    };
    options
}
