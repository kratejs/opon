//! The embedder's side of modules: hosts, native modules and errors.

use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::module::{ImportRequest, Loaded, Module, ModuleHost};
use opon_vm::promise::{Job, PromiseData, PromiseState};
use opon_vm::shape::attr;
use opon_vm::{Object, Result, Runtime, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// Modules from a table. Names starting with `later:` arrive in a job.
#[derive(Default)]
struct Table {
    sources: RefCell<HashMap<String, String>>,
    loads: RefCell<Vec<String>>,
}

impl ModuleHost for Table {
    fn resolve(&self, _: &mut Runtime, request: &ImportRequest) -> Result<String> {
        Ok(request.specifier.trim_start_matches("./").to_string())
    }
    fn load(&self, rt: &mut Runtime, key: &str, _: &[(String, String)]) -> Result<Loaded> {
        self.loads.borrow_mut().push(key.to_string());
        let source = self.sources.borrow().get(key).cloned();
        let Some(text) = source else {
            return rt.throw_type(&format!("no module {key}"));
        };
        let options = ScriptOptions::default();
        if !key.starts_with("later:") {
            return Ok(Loaded::Source {
                text: text.into_bytes(),
                options,
            });
        }
        let promise = rt.new_promise();
        let text = rt.string_value(&text);
        let (resolve, _) = rt.resolving_functions(promise);
        let realm = rt.realm;
        rt.enqueue(Job::Call {
            function: resolve.into(),
            args: vec![text],
            realm,
        });
        Ok(Loaded::Later { promise, options })
    }
    fn import_meta(&self, rt: &mut Runtime, module: Module, meta: Object) -> Result<()> {
        let (key, url) = (rt.key("url"), rt.string_value(&module.key));
        rt.put_own(meta, key, url, attr::ALL);
        Ok(())
    }
}

fn runtime(sources: &[(&str, &str)]) -> (Box<Runtime>, Rc<Table>) {
    let mut rt = Runtime::new();
    rt.new_realm();
    let table = Rc::new(Table::default());
    for (key, text) in sources {
        table
            .sources
            .borrow_mut()
            .insert(key.to_string(), text.to_string());
    }
    rt.hooks.modules = Some(table.clone());
    (rt, table)
}

/// The state of `import(key)` once nothing is left to do.
fn import(rt: &mut Runtime, key: &str) -> std::result::Result<Object, String> {
    rt.enter(|rt| {
        let promise = rt.import_module(key, None).unwrap();
        rt.run_jobs().unwrap();
        let data = promise.data::<PromiseData>().unwrap();
        match data.state {
            PromiseState::Fulfilled => Ok(data.value.as_object().unwrap()),
            PromiseState::Rejected => {
                let error = data.value.as_object().expect("an error");
                Err(rt
                    .get_str(error, "message")
                    .unwrap()
                    .as_string()
                    .unwrap()
                    .to_rust_string())
            }
            PromiseState::Pending => Err("pending".into()),
        }
    })
}

fn number(rt: &mut Runtime, o: Object, key: &str) -> f64 {
    rt.get_str(o, key).unwrap().as_number()
}

#[test]
fn graph_with_promised_sources() {
    let (mut rt, table) = runtime(&[
        (
            "a",
            "import { b } from 'later:b'; import { c } from 'c'; export const sum = b + c;",
        ),
        ("later:b", "import { c } from 'c'; export const b = c * 10;"),
        ("c", "export const c = 4;"),
    ]);
    let ns = import(&mut rt, "a").unwrap();
    assert_eq!(number(&mut rt, ns, "sum"), 44.0);
    // Shared modules are asked for once.
    assert_eq!(table.loads.borrow().iter().filter(|k| *k == "c").count(), 1);
}

#[test]
fn native_module_runs_once_and_updates() {
    let (mut rt, _) = runtime(&[
        (
            "a",
            "import { n } from 'native'; import 'b'; export { n }; export const read = () => n;",
        ),
        (
            "b",
            "import * as ns from 'native'; export const same = ns.n;",
        ),
    ]);
    let runs = Rc::new(Cell::new(0));
    let counter = runs.clone();
    let native = rt.new_native_module(
        "native",
        &["n", "other"],
        Rc::new(move |rt, module| {
            counter.set(counter.get() + 1);
            rt.set_module_export(module, "n", Value::int(7))?;
            assert!(
                rt.set_module_export(module, "missing", Value::NULL)
                    .is_err()
            );
            rt.take_exception();
            Ok(())
        }),
    );
    rt.register_module("native", native);
    let ns = import(&mut rt, "a").unwrap();
    assert_eq!(number(&mut rt, ns, "n"), 7.0);
    assert_eq!(runs.get(), 1);
    rt.set_module_export(native, "n", Value::int(8)).unwrap();
    assert_eq!(number(&mut rt, ns, "n"), 8.0);
}

#[test]
fn native_module_that_throws() {
    let (mut rt, _) = runtime(&[("a", "import 'native';")]);
    let native = rt.new_native_module("native", &[], Rc::new(|rt, _| rt.throw_type("broken")));
    rt.register_module("native", native);
    assert_eq!(import(&mut rt, "a").unwrap_err(), "broken");
    assert_eq!(import(&mut rt, "a").unwrap_err(), "broken");
}

#[test]
fn evaluation_errors_are_kept_and_load_errors_are_not() {
    let (mut rt, table) = runtime(&[
        (
            "bad",
            "globalThis.runs = (globalThis.runs || 0) + 1; throw new Error('run ' + runs);",
        ),
        ("a", "import 'gone';"),
    ]);
    assert_eq!(import(&mut rt, "bad").unwrap_err(), "run 1");
    assert_eq!(import(&mut rt, "bad").unwrap_err(), "run 1");
    assert_eq!(import(&mut rt, "a").unwrap_err(), "no module gone");
    table
        .sources
        .borrow_mut()
        .insert("gone".into(), String::new());
    assert!(import(&mut rt, "a").is_ok());
}

#[test]
fn link_errors_name_the_module() {
    let (mut rt, _) = runtime(&[
        ("a", "import { x } from 'b';"),
        ("b", "export const y = 1;"),
        ("c", "export * from 'b'; export * from 'd'; "),
        ("d", "export const y = 2;"),
        ("e", "import { y } from 'c';"),
    ]);
    let expected = "The requested module 'b' does not provide an export named 'x'";
    assert_eq!(import(&mut rt, "a").unwrap_err(), expected);
    // Linking may be tried again.
    assert_eq!(import(&mut rt, "a").unwrap_err(), expected);
    let expected = "The requested module 'c' contains conflicting star exports for name 'y'";
    assert_eq!(import(&mut rt, "e").unwrap_err(), expected);
}

#[test]
fn meta_and_referrers() {
    let (mut rt, _) = runtime(&[(
        "dir",
        "export const url = import.meta.url; export const same = import.meta === import.meta;",
    )]);
    let ns = import(&mut rt, "./dir").unwrap();
    let url = rt
        .get_str(ns, "url")
        .unwrap()
        .as_string()
        .unwrap()
        .to_rust_string();
    assert_eq!(url, "dir");
    assert!(rt.get_str(ns, "same").unwrap().as_bool());
}

#[test]
fn step_by_step() {
    let (mut rt, _) = runtime(&[]);
    let source = Source::new("main", "export let x = await 5; export default x + 1;");
    let ns = rt.enter(|rt| {
        let module = rt
            .compile_module(&source, &ScriptOptions::default())
            .unwrap();
        assert!(rt.link_module(module).is_err());
        rt.take_exception();
        rt.load_requested_modules(module).unwrap();
        rt.link_module(module).unwrap();
        rt.evaluate_module(module).unwrap();
        rt.run_jobs().unwrap();
        rt.module_namespace(module).unwrap()
    });
    assert_eq!(number(&mut rt, ns, "x"), 5.0);
    assert_eq!(number(&mut rt, ns, "default"), 6.0);
}

#[test]
fn without_a_host() {
    let mut rt = Runtime::new();
    rt.new_realm();
    assert_eq!(
        import(&mut rt, "x").unwrap_err(),
        "Cannot load module 'x': there is no loader"
    );
}
