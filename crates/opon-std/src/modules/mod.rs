//! The modules `qjs:std`, `qjs:os` and `qjs:bjson`.

mod bjson;
pub mod os_module;
mod std_module;

use opon_vm::function::NativeFn;
use opon_vm::module::Module;
use opon_vm::{Result, Runtime, Value};
use std::rc::Rc;

/// One export.
#[derive(Clone, Copy)]
enum Export {
    Function(NativeFn, u32, i32),
    Int(i64),
    Text(&'static str),
    /// Made when the module is evaluated.
    Make(fn(&mut Runtime) -> Result),
}
type Exports = &'static [(&'static str, Export)];

const fn function(f: NativeFn, length: u32) -> Export {
    Export::Function(f, length, 0)
}
const fn with_magic(f: NativeFn, length: u32, magic: i32) -> Export {
    Export::Function(f, length, magic)
}

fn exports(key: &str) -> Option<Exports> {
    Some(match key {
        "qjs:std" => std_module::EXPORTS,
        "qjs:os" => os_module::EXPORTS,
        "qjs:bjson" => bjson::EXPORTS,
        _ => return None,
    })
}

/// The key of a built-in module that a specifier names: `std` is `qjs:std`.
pub fn builtin_key(specifier: &str) -> Option<&'static str> {
    Some(match specifier {
        "std" | "qjs:std" => "qjs:std",
        "os" | "qjs:os" => "qjs:os",
        "bjson" | "qjs:bjson" => "qjs:bjson",
        _ => return None,
    })
}

/// Makes a built-in module in the current realm.
pub fn load(rt: &mut Runtime, key: &str) -> Option<Module> {
    let exports = exports(key)?;
    let names: Vec<&str> = exports.iter().map(|e| e.0).collect();
    Some(rt.new_native_module(
        key,
        &names,
        Rc::new(move |rt, module| evaluate(rt, module, exports)),
    ))
}

fn evaluate(rt: &mut Runtime, module: Module, exports: Exports) -> Result<()> {
    for (name, export) in exports {
        let value: Value = match export {
            Export::Function(f, length, magic) => {
                let key = rt.key(name);
                rt.new_native_function(key, *length, *f, *magic).into()
            }
            Export::Int(n) => Value::number(*n as f64),
            Export::Text(text) => rt.string_value(text),
            Export::Make(make) => make(rt)?,
        };
        rt.set_module_export(module, name, value)?;
    }
    Ok(())
}
