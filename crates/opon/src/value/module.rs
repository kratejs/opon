//! Types for loading and handling JavaScript modules.

use alloc::vec::Vec;
use core::{ffi::CStr, marker::PhantomData, result::Result as StdResult};
use opon_bytecode::serialize::{Program, ReadError};
use opon_vm::{
    self as vm,
    code::Source,
    module::{Module as RawModule, ModuleStatus},
};

use crate::{
    Ctx, Error, FromAtom, FromJs, IntoAtom, IntoJs, Object, Promise, Result, StdString, Value,
    result::callback, serialize,
};

/// Endianness of written bytecode. It is always little-endian and can be read
/// on any machine, so this changes nothing.
#[derive(Default, Clone, Copy, Debug)]
pub enum WriteOptionsEndianness {
    /// Native byte order.
    #[default]
    Native,
    /// Little-endian byte order.
    Little,
    /// Big-endian byte order.
    Big,
    /// Swap the byte order.
    Swap,
}

/// Module write options.
#[derive(Default, Clone, Debug)]
pub struct WriteOptions {
    /// Endianness of the module bytecode.
    pub endianness: WriteOptionsEndianness,
    /// Allow SharedArrayBuffer. Has no meaning for modules.
    pub allow_shared_array_buffer: bool,
    /// Allow object references. Has no meaning for modules.
    pub object_reference: bool,
    /// Leave out the source text: `toString` shows functions as native ones.
    /// Stack traces keep their lines and columns.
    pub strip_source: bool,
    /// Leave out debug data: the source text and the positions.
    pub strip_debug: bool,
}

/// Trait to define native modules.
pub trait ModuleDef {
    /// The exports of the module should be declared in this function.
    fn declare<'js>(decl: &Declarations<'js>) -> Result<()> {
        let _ = decl;
        Ok(())
    }
    /// The exports of the module should be set in this function.
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let _ = (exports, ctx);
        Ok(())
    }
}

/// A struct for declaring the exported names of a module.
pub struct Declarations<'js>(Module<'js, Declared>);

impl<'js> Declarations<'js> {
    /// Declare a new exported name.
    pub fn declare<N>(&self, name: N) -> Result<&Self>
    where
        N: Into<Vec<u8>>,
    {
        let name = StdString::from_utf8(name.into())?;
        self.0
            .ctx()
            .run(|rt| rt.add_module_export(self.0.raw(), &name))?;
        Ok(self)
    }

    /// Declare a new exported name.
    pub fn declare_c_str(&self, name: &CStr) -> Result<&Self> {
        self.declare(name.to_bytes())
    }

    /// Return the module being declared.
    pub fn module(&self) -> &Module<'js, Declared> {
        &self.0
    }
}

/// A struct used for setting the value of previously exported names.
pub struct Exports<'js>(Module<'js, Declared>);

impl<'js> Exports<'js> {
    /// Export a new value from the module.
    pub fn export<N: Into<Vec<u8>>, T: IntoJs<'js>>(&self, name: N, value: T) -> Result<&Self> {
        let name = StdString::from_utf8(name.into())?;
        let value = value.into_js(self.0.ctx())?;
        let rt = self.0.ctx().rt();
        if rt
            .set_module_export(self.0.raw(), &name, value.as_js_value())
            .is_err()
        {
            rt.catch_any();
            return Err(Error::InvalidExport);
        }
        Ok(self)
    }

    /// Export a new value from the module.
    pub fn export_c_str<T: IntoJs<'js>>(&self, name: &CStr, value: T) -> Result<&Self> {
        self.export(name.to_bytes(), value)
    }

    /// Return the module being exported.
    pub fn module(&self) -> &Module<'js, Declared> {
        &self.0
    }
}

/// A JavaScript module marked as declared, but not yet evaluated.
#[derive(Clone, Copy, Debug)]
pub struct Declared;
/// A JavaScript module marked as having been evaluated.
#[derive(Clone, Copy, Debug)]
pub struct Evaluated;

/// A JavaScript module.
///
/// The type parameter says whether it was evaluated: [`Module::declare`]
/// gives one that was not, [`Module::eval`] runs it.
#[derive(Debug)]
pub struct Module<'js, T = Declared> {
    value: Value<'js>,
    _type_marker: PhantomData<T>,
}

impl<T> Clone for Module<'_, T> {
    fn clone(&self) -> Self {
        Module {
            value: self.value.clone(),
            _type_marker: PhantomData,
        }
    }
}

impl<'js, T> Module<'js, T> {
    pub(crate) fn from_raw(ctx: Ctx<'js>, module: RawModule) -> Self {
        Module {
            value: Value::from_js_value(ctx, module.to_value()),
            _type_marker: PhantomData,
        }
    }
    pub(crate) fn raw(&self) -> RawModule {
        RawModule::from_value(self.value.as_js_value()).expect("the module was collected")
    }
    pub(crate) fn as_value(&self) -> &Value<'js> {
        &self.value
    }

    /// Returns the name of the module
    pub fn name<N>(&self) -> Result<N>
    where
        N: FromAtom<'js>,
    {
        let name = self.raw().key.clone();
        N::from_atom(crate::Atom::from_str(self.ctx().clone(), &name)?)
    }

    /// Returns the [`Ctx`] object associated with this value
    pub fn ctx(&self) -> &Ctx<'js> {
        self.value.ctx()
    }
}

/// Registers a new module, so that others can import it.
fn register<'js>(ctx: &Ctx<'js>, module: RawModule) -> Module<'js, Declared> {
    ctx.in_realm(|rt| rt.register_module(&module.key.clone(), module));
    Module::from_raw(ctx.clone(), module)
}

impl<'js> Module<'js, Declared> {
    /// Declares a module in the context.
    ///
    /// This function doesn't execute the module, instead it only declares that the module exists,
    /// and has a certain source. A name that ends in `.ts` or `.mts` means that it is TypeScript.
    pub fn declare<N, S>(ctx: Ctx<'js>, name: N, source: S) -> Result<Module<'js, Declared>>
    where
        N: Into<Vec<u8>>,
        S: Into<Vec<u8>>,
    {
        let name = StdString::from_utf8(name.into())?;
        let typescript = is_typescript(&name);
        Self::declare_as(ctx, name, source.into(), typescript)
    }

    /// Declares a module written in TypeScript, whatever its name.
    pub fn declare_typescript<N, S>(
        ctx: Ctx<'js>,
        name: N,
        source: S,
    ) -> Result<Module<'js, Declared>>
    where
        N: Into<Vec<u8>>,
        S: Into<Vec<u8>>,
    {
        Self::declare_as(ctx, StdString::from_utf8(name.into())?, source.into(), true)
    }

    fn declare_as(
        ctx: Ctx<'js>,
        name: StdString,
        source: Vec<u8>,
        typescript: bool,
    ) -> Result<Self> {
        let source = Source::new(name, source);
        let options = script_options(typescript);
        let module = ctx.run(|rt| rt.compile_module(&source, &options))?;
        Ok(register(&ctx, module))
    }

    /// Declare a module defined by the Rust type `D` in the context.
    pub fn declare_def<D, N>(ctx: Ctx<'js>, name: N) -> Result<Module<'js, Declared>>
    where
        N: Into<Vec<u8>>,
        D: ModuleDef,
    {
        let name = StdString::from_utf8(name.into())?;
        let evaluate = alloc::rc::Rc::new(|rt: &mut vm::Runtime, module: RawModule| {
            callback(rt, |ctx| {
                let exports = Exports(Module::from_raw(ctx.clone(), module));
                D::evaluate(ctx, &exports)
            })
        });
        let module = ctx.in_realm(|rt| rt.new_native_module(&name, &[], evaluate));
        let declarations = Declarations(Module::from_raw(ctx.clone(), module));
        D::declare(&declarations)?;
        Ok(register(&ctx, module))
    }

    /// Declares and evaluates a module.
    ///
    /// Returns a promise for the end of the evaluation. Use [`Module::declare`] and
    /// [`Module::eval`] to get at the module's exports.
    pub fn evaluate<N, S>(ctx: Ctx<'js>, name: N, source: S) -> Result<Promise<'js>>
    where
        N: Into<Vec<u8>>,
        S: Into<Vec<u8>>,
    {
        Ok(Self::declare(ctx, name, source)?.eval()?.1)
    }

    /// Declares a module in the context and evaluates it.
    pub fn evaluate_def<D, N>(
        ctx: Ctx<'js>,
        name: N,
    ) -> Result<(Module<'js, Evaluated>, Promise<'js>)>
    where
        N: Into<Vec<u8>>,
        D: ModuleDef,
    {
        let module = Self::declare_def::<D, N>(ctx, name)?;
        module.eval()
    }

    /// Load a module from bytecode, as [`Module::write`] made it.
    ///
    /// Functions are decoded when they are first used, from a copy of `bytes`.
    /// See [`Module::load_static`] for bytecode that is a part of the program.
    ///
    /// # Safety
    /// Bytecode is checked for its format, version and integrity, and damaged
    /// data is an error. Each function is checked for the bounds of everything it
    /// refers to before it runs; one that fails, which only forged data can,
    /// throws a `SyntaxError` when it is called. But what the compiler guarantees
    /// about how instructions follow one another is not proved again: only load
    /// data that this crate wrote.
    pub unsafe fn load(ctx: Ctx<'js>, bytes: &[u8]) -> Result<Module<'js, Declared>> {
        Self::load_program(ctx, opon_bytecode::serialize::read(bytes))
    }

    /// As [`Module::load`], without copying the bytes.
    ///
    /// # Safety
    /// As [`Module::load`].
    pub unsafe fn load_static(
        ctx: Ctx<'js>,
        bytes: &'static [u8],
    ) -> Result<Module<'js, Declared>> {
        Self::load_program(ctx, opon_bytecode::serialize::read_static(bytes))
    }

    fn load_program(
        ctx: Ctx<'js>,
        program: StdResult<Program, ReadError>,
    ) -> Result<Module<'js, Declared>> {
        let program = match program {
            Ok(program) => program,
            Err(error) => return Err(serialize::throw(&ctx, &error)),
        };
        if program.unit.module.is_none() {
            return Err(crate::Exception::throw_syntax(
                &ctx,
                "The bytecode is not that of a module",
            ));
        }
        let source = Source::of_program(program.name, program.source, program.lines);
        let module = ctx.in_realm(|rt| rt.module_from_unit(program.unit, &source));
        Ok(register(&ctx, module))
    }

    /// Evaluate the module.
    ///
    /// This function doesn't return an evaluation error, instead it returns a promise which when
    /// resolved indicates that the module was fully evaluated. It fails when the module's imports
    /// cannot be loaded or do not exist.
    pub fn eval(self) -> Result<(Module<'js, Evaluated>, Promise<'js>)> {
        let module = self.raw();
        let promise = self.ctx().run(|rt| rt.run_module(module))?;
        let promise = Promise::from_js_value(self.ctx().clone(), promise);
        Ok((
            Module {
                value: self.value,
                _type_marker: PhantomData,
            },
            promise,
        ))
    }

    /// Import a module, as `import()` does.
    ///
    /// Returns a promise which resolves to the module's namespace.
    pub fn import<S: Into<Vec<u8>>>(ctx: &Ctx<'js>, specifier: S) -> Result<Promise<'js>> {
        let specifier = StdString::from_utf8(specifier.into())?;
        let promise = ctx.run(|rt| {
            let referrer = rt.script_name(1);
            rt.import_module(&specifier, referrer.as_deref())
        })?;
        Ok(Promise::from_js_value(ctx.clone(), promise))
    }
}

impl<'js, T> Module<'js, T> {
    /// Write the module's code out as bytecode, for [`Module::load`].
    pub fn write(&self, options: WriteOptions) -> Result<Vec<u8>> {
        let module = self.raw();
        let Some((unit, source)) = module.compiled() else {
            let message = "A module written in Rust has no bytecode";
            return Err(crate::Exception::throw_type(self.ctx(), message));
        };
        let options = opon_bytecode::serialize::Options {
            strip_source: options.strip_source || options.strip_debug,
            strip_positions: options.strip_debug,
        };
        Ok(opon_bytecode::serialize::write(
            unit,
            &source.name,
            &source.text,
            &options,
        ))
    }

    /// Return the `import.meta` object of a module
    pub fn meta(&self) -> Result<Object<'js>> {
        let module = self.raw();
        let meta = self.ctx().run(|rt| rt.module_meta(module))?;
        Ok(Object::from_js_value(self.ctx().clone(), meta))
    }
}

impl<'js> Module<'js, Evaluated> {
    /// Returns the module namespace, an object containing all the module exported values.
    pub fn namespace(&self) -> Result<Object<'js>> {
        let module = self.raw();
        if matches!(module.status(), ModuleStatus::New | ModuleStatus::Unlinked) {
            let message = "The module's imports are still being loaded";
            return Err(crate::Exception::throw_type(self.ctx(), message));
        }
        let namespace = self.ctx().run(|rt| rt.module_namespace(module))?;
        Ok(Object::from_js_value(self.ctx().clone(), namespace))
    }

    /// Return exported value with a specific name from the module.
    pub fn get<N, T>(&self, name: N) -> Result<T>
    where
        N: IntoAtom<'js>,
        T: FromJs<'js>,
    {
        self.namespace()?.get(name)
    }

    /// Cast the specific module back to declared
    pub fn into_declared(self) -> Module<'js, Declared> {
        Module {
            value: self.value,
            _type_marker: PhantomData,
        }
    }
}

pub(crate) fn is_typescript(name: &str) -> bool {
    [".ts", ".mts", ".cts"].iter().any(|e| name.ends_with(e))
}
pub(crate) fn script_options(typescript: bool) -> vm::eval::ScriptOptions {
    vm::eval::ScriptOptions {
        typescript,
        transform_types: typescript,
        ..Default::default()
    }
}

#[cfg(test)]
mod test {

    use super::*;
    use crate::*;

    pub struct RustModule;

    impl ModuleDef for RustModule {
        fn declare(define: &Declarations) -> Result<()> {
            define.declare_c_str(c"hello")?;
            Ok(())
        }

        fn evaluate<'js>(_ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
            exports.export_c_str(c"hello", "world")?;
            Ok(())
        }
    }

    pub struct CrashingRustModule;

    impl ModuleDef for CrashingRustModule {
        fn declare(_: &Declarations) -> Result<()> {
            Ok(())
        }

        fn evaluate<'js>(ctx: &Ctx<'js>, _exports: &Exports<'js>) -> Result<()> {
            ctx.eval::<(), _>(r#"throw new Error("kaboom")"#)?;
            Ok(())
        }
    }

    #[test]
    fn from_rust_def() {
        test_with(|ctx| {
            Module::declare_def::<RustModule, _>(ctx, "rust_mod").unwrap();
        })
    }

    #[test]
    fn from_rust_def_eval() {
        test_with(|ctx| {
            let _ = Module::evaluate_def::<RustModule, _>(ctx, "rust_mod").unwrap();
        })
    }

    #[test]
    fn import_native() {
        test_with(|ctx| {
            Module::declare_def::<RustModule, _>(ctx.clone(), "rust_mod").unwrap();
            Module::evaluate(
                ctx.clone(),
                "test",
                r#"
                import { hello } from "rust_mod";

                globalThis.hello = hello;
            "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
            let text = ctx
                .globals()
                .get::<_, String>("hello")
                .unwrap()
                .to_string()
                .unwrap();
            assert_eq!(text.as_str(), "world");
        })
    }

    #[test]
    fn import_async() {
        test_with(|ctx| {
            Module::declare(
                ctx.clone(),
                "rust_mod",
                "
                async function foo(){
                    return 'world';
                };
                export let hello = await foo();
            ",
            )
            .unwrap();
            Module::evaluate(
                ctx.clone(),
                "test",
                r#"
                import { hello } from "rust_mod";
                globalThis.hello = hello;
            "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
            let text = ctx
                .globals()
                .get::<_, String>("hello")
                .unwrap()
                .to_string()
                .unwrap();
            assert_eq!(text.as_str(), "world");
        })
    }

    #[test]
    fn import() {
        test_with(|ctx| {
            Module::declare_def::<RustModule, _>(ctx.clone(), "rust_mod").unwrap();
            let val: Object = Module::import(&ctx, "rust_mod").unwrap().finish().unwrap();
            let hello: StdString = val.get("hello").unwrap();

            assert_eq!(&hello, "world");
        })
    }

    #[test]
    #[should_panic(expected = "kaboom")]
    fn import_crashing() {
        use crate::{CatchResultExt, Context, Runtime};

        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            Module::declare_def::<CrashingRustModule, _>(ctx.clone(), "bad_rust_mod").unwrap();
            let _: Value = Module::import(&ctx, "bad_rust_mod")
                .catch(&ctx)
                .unwrap()
                .finish()
                .catch(&ctx)
                .unwrap();
        });
    }

    #[test]
    fn eval_crashing_module_inside_module() {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        ctx.with(|ctx| {
            let globals = ctx.globals();
            let eval_crashing = |ctx: Ctx| {
                Module::evaluate(ctx, "test2", "throw new Error(1)").map(|x| x.finish::<()>())
            };
            let function = Function::new(ctx.clone(), eval_crashing).unwrap();
            globals.set("eval_crashing", function).unwrap();

            let res = Module::evaluate(ctx, "test", " eval_crashing(); ")
                .unwrap()
                .finish::<()>();
            assert!(res.is_err())
        });
    }

    #[test]
    fn access_before_fully_evaluating_module() {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        ctx.with(|ctx| {
            let decl = Module::declare(
                ctx,
                "test",
                r#"
                async function async_res(){
                    return await (async () => {
                        return "OK"
                    })()
                };

                export let res = await async_res()
            "#,
            )
            .unwrap();

            let (decl, promise) = decl.eval().unwrap();

            let ns = decl.namespace().unwrap();
            ns.get::<_, ()>("res").unwrap_err();

            promise.finish::<()>().unwrap();

            assert_eq!(ns.get::<_, std::string::String>("res").unwrap(), "OK");
        });
    }

    #[test]
    fn from_javascript() {
        test_with(|ctx| {
            let (module, promise) = Module::declare(
                ctx.clone(),
                "Test",
                r#"
            export var a = 2;
            export function foo(){ return "bar"}
            export class Baz{
                quel = 3;
                constructor(){
                }
            }
                "#,
            )
            .unwrap()
            .eval()
            .unwrap();

            promise.finish::<()>().unwrap();

            assert_eq!(module.name::<StdString>().unwrap(), "Test");
            let _ = module.meta().unwrap();

            let ns = module.namespace().unwrap();

            assert!(ns.contains_key("a").unwrap());
            assert!(ns.contains_key("foo").unwrap());
            assert!(ns.contains_key("Baz").unwrap());

            assert_eq!(ns.get::<_, u32>("a").unwrap(), 2u32);
        });
    }
}
