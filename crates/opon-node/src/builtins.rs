//! Node's JavaScript library as `build.rs` compiled it, and the binding that
//! its loader uses.

use crate::env::env;
use crate::support::{Binding, methods, set};
use opon_bytecode::serialize;
use opon_vm::code::Source;
use opon_vm::{Args, Object, Result, Runtime, Value};

/// One module of the library. The ranges are in `LIBRARY`.
pub struct Builtin {
    pub id: &'static str,
    code: (usize, usize),
    text: (usize, usize),
}

static LIBRARY: &[u8] = include_bytes!(concat!(std::env!("OUT_DIR"), "/library.bin"));
/// Sorted by id.
pub static BUILTINS: &[Builtin] = include!(concat!(std::env!("OUT_DIR"), "/index.rs"));

impl Builtin {
    pub fn find(id: &str) -> Option<&'static Builtin> {
        BUILTINS
            .binary_search_by(|b| b.id.cmp(id))
            .ok()
            .map(|i| &BUILTINS[i])
    }

    /// The module's text with the function around it.
    fn wrapped_text(&self) -> Vec<u8> {
        miniz_oxide::inflate::decompress_to_vec(&LIBRARY[self.text.0..self.text.1])
            .expect("the build made it")
    }

    /// The module's text as its file has it.
    pub fn text(&self) -> String {
        let text = String::from_utf8(self.wrapped_text()).expect("the build checked it");
        let start = text.find(") {").expect("there is a head") + 3;
        text[start..text.len() - 3].to_string()
    }

    /// The function around the module.
    pub fn function(&'static self, rt: &mut Runtime) -> Result {
        #[cfg(debug_assertions)]
        if let Some(function) = self.from_directory(rt) {
            return function;
        }
        // SAFETY: the bytes are what this very build wrote.
        let program = unsafe { serialize::read_unchecked(&LIBRARY[self.code.0..self.code.1]) };
        let program = program.expect("the build made it");
        let prefix = head_length(self.id);
        let source = Source::lazy(program.name, prefix, || self.wrapped_text());
        let code = rt.load_unit(program.unit, source, Value::UNDEFINED);
        let this = rt.realm.global_this;
        rt.run_code(code, Value::NULL, this)
    }
}

#[cfg(debug_assertions)]
impl Builtin {
    /// For working on patches without building: a file in the directory
    /// `OPON_NODE_LIB` takes the place of the built-in one.
    fn from_directory(&self, rt: &mut Runtime) -> Option<Result> {
        let directory = std::env::var_os("OPON_NODE_LIB")?;
        let text =
            std::fs::read(std::path::Path::new(&directory).join(format!("{}.js", self.id))).ok()?;
        let head = format!("(function ({}) {{", crate::parameters::parameters(self.id));
        let prefix = head.len() as u32;
        let text = [head.as_bytes(), &text, b"\n})"].concat();
        let source = Source::with_prefix(format!("node:{}", self.id), text, prefix);
        Some(rt.eval_script(&source, &Default::default()))
    }
}

/// Length of what `build.rs` puts in front of a module.
fn head_length(id: &str) -> u32 {
    ("(function (".len() + crate::parameters::parameters(id).len() + ") {".len()) as u32
}

/// Runs one of the scripts of `internal/bootstrap/` or `internal/main/`.
pub fn run_script(rt: &mut Runtime, id: &str) -> Result {
    let Some(builtin) = Builtin::find(id) else {
        return rt.throw_type(&format!("There is no built-in script '{id}'"));
    };
    let function = builtin.function(rt)?;
    let env = env(rt);
    let args = [
        env.process.into(),
        env.require,
        env.internal_binding,
        env.primordials,
    ];
    rt.call(function, Value::UNDEFINED, &args)
}

pub static BINDING: Binding = Binding {
    name: "builtins",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("compileFunction", compile_function),
            ("setInternalLoaders", |rt, args| {
                let mut env = env(rt);
                (env.internal_binding, env.require) = (args.get(0), args.get(1));
                Ok(Value::UNDEFINED)
            }),
            // It is all bytecode from the start.
            ("hasCachedBuiltins", |_, _| Ok(true.into())),
            ("getCacheUsage", get_cache_usage),
        ],
    );
    let ids = rt.new_array();
    rt.reserve_elements(ids, BUILTINS.len());
    for builtin in BUILTINS {
        let id = rt.string_value(builtin.id);
        crate::support::push(rt, ids, id);
    }
    set(rt, target, "builtinIds", ids.into());
    let config = rt.string_value(include_str!("config.json"));
    set(rt, target, "config", config);
    rt.define_lazy(target, "natives", opon_vm::shape::attr::ALL, |rt| {
        let natives = rt.new_object();
        for builtin in BUILTINS {
            let text = rt.string_value(&builtin.text());
            set(rt, natives, builtin.id, text);
        }
        natives.into()
    });
    rt.define_lazy(
        target,
        "builtinCategories",
        opon_vm::shape::attr::ALL,
        |rt| {
            let categories = rt.new_object();
            let can = rt.new_array();
            for builtin in BUILTINS {
                let id = rt.string_value(builtin.id);
                crate::support::push(rt, can, id);
            }
            let cannot = rt.new_array();
            set(rt, categories, "cannotBeRequired", cannot.into());
            set(rt, categories, "canBeRequired", can.into());
            categories.into()
        },
    );
    Ok(())
}

fn compile_function(rt: &mut Runtime, args: &Args) -> Result {
    let id = rt.to_string(args.get(0))?.to_rust_string();
    match Builtin::find(&id) {
        Some(builtin) => builtin.function(rt),
        None => rt.throw_error(
            opon_vm::error::ErrorKind::Error,
            &format!("No such built-in module: {id}"),
        ),
    }
}

fn get_cache_usage(rt: &mut Runtime, _: &Args) -> Result {
    let usage = rt.new_object();
    for name in [
        "compiledWithCache",
        "compiledWithoutCache",
        "compiledInSnapshot",
    ] {
        let empty = rt.new_array();
        set(rt, usage, name, empty.into());
    }
    Ok(usage.into())
}
