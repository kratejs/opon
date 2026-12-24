//! Loaders and resolvers for loading JS modules.

use alloc::string::String;

use crate::{Ctx, Module, Object, Result, module::Declared, object::ObjectKeysIter};

mod builtin_loader;
mod builtin_resolver;
pub mod bundle;
mod compile;
mod file_resolver;
mod module_loader;
mod script_loader;
mod util;

pub use builtin_loader::BuiltinLoader;
pub use builtin_resolver::BuiltinResolver;
pub use compile::Compile;
pub use file_resolver::FileResolver;
pub use module_loader::ModuleLoader;
pub use script_loader::ScriptLoader;

#[cfg(feature = "phf")]
/// The type of bundle that the `embed!` macro returns
pub type Bundle = bundle::Bundle<bundle::PhfBundleData<bundle::Bytecode>>;

#[cfg(not(feature = "phf"))]
/// The type of bundle that the `embed!` macro returns
pub type Bundle = bundle::Bundle<bundle::ScaBundleData<bundle::Bytecode>>;

/// Module resolver interface
pub trait Resolver: crate::markers::ParallelSend {
    /// Normalize module name
    ///
    /// The resolving may looks like:
    ///
    /// ```no_run
    /// # use opon::{Ctx, Result, Error};
    /// # fn default_resolve<'js>(_ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String> {
    /// Ok(if !name.starts_with('.') {
    ///     name.into()
    /// } else {
    ///     let mut split = base.rsplitn(2, '/');
    ///     let path = match (split.next(), split.next()) {
    ///         (_, Some(path)) => path,
    ///         _ => "",
    ///     };
    ///     format!("{path}/{name}")
    /// })
    /// # }
    /// ```
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String>;
}

/// Import attributes from statements like `import x from "y" with { type: "json" }`
#[derive(Clone, Debug)]
pub struct ImportAttributes<'js>(pub(crate) Object<'js>);

impl<'js> ImportAttributes<'js> {
    /// Get an attribute value by key
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        self.0.get(key)
    }

    /// Get the `type` attribute (shorthand for `get("type")`)
    pub fn get_type(&self) -> Result<Option<String>> {
        self.get("type")
    }

    /// Get an iterator over the attribute keys
    pub fn keys(&self) -> ObjectKeysIter<'js, String> {
        self.0.keys()
    }
}

/// Module loader interface
pub trait Loader: crate::markers::ParallelSend {
    /// Load module by name with import attributes
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>>;
}

macro_rules! loader_impls {
    ($($t:ident)*) => {
        loader_impls!(@sub @mark $($t)*);
    };
    (@sub $($lead:ident)* @mark $head:ident $($rest:ident)*) => {
        loader_impls!(@impl $($lead)*);
        loader_impls!(@sub $($lead)* $head @mark $($rest)*);
    };
    (@sub $($lead:ident)* @mark) => {
        loader_impls!(@impl $($lead)*);
    };
    (@impl $($t:ident)*) => {
            impl<$($t,)*> Resolver for ($($t,)*)
            where
                $($t: Resolver,)*
            {
                #[allow(non_snake_case)]
                #[allow(unused_mut)]
                fn resolve<'js>(
                    &mut self,
                    _ctx: &Ctx<'js>,
                    base: &str,
                    name: &str,
                    _attributes: Option<ImportAttributes<'js>>,
                ) -> Result<String> {
                    let mut messages = alloc::vec::Vec::<alloc::string::String>::new();
                    let ($($t,)*) = self;
                    $(
                        match $t.resolve(_ctx, base, name, _attributes.clone()) {
                            // Still could try the next resolver
                            Err($crate::Error::Resolving { message, .. }) => {
                                message.map(|message| messages.push(message));
                            },
                            result => return result,
                        }
                    )*
                    // Unable to resolve module name
                    Err(if messages.is_empty() {
                        $crate::Error::new_resolving(base, name)
                    } else {
                        $crate::Error::new_resolving_message(base, name, messages.join("\n"))
                    })
                }
            }

            impl< $($t,)*> $crate::loader::Loader for ($($t,)*)
            where
                $($t: $crate::loader::Loader,)*
            {
                #[allow(non_snake_case)]
                #[allow(unused_mut)]
                fn load<'js>(
                    &mut self,
                    _ctx: &Ctx<'js>,
                    name: &str,
                    _attributes: Option<$crate::loader::ImportAttributes<'js>>,
                ) -> Result<Module<'js, Declared>> {
                    let mut messages = alloc::vec::Vec::<alloc::string::String>::new();
                    let ($($t,)*) = self;
                    $(
                        match $t.load(_ctx, name, _attributes.clone()) {
                            // Still could try the next loader
                            Err($crate::Error::Loading { message, .. }) => {
                                message.map(|message| messages.push(message));
                            },
                            result => return result,
                        }
                    )*
                    // Unable to load module
                    Err(if messages.is_empty() {
                        $crate::Error::new_loading(name)
                    } else {
                        $crate::Error::new_loading_message(name, messages.join("\n"))
                    })
                }
            }
    };
}
loader_impls!(A B C D E F G H);

#[cfg(test)]
mod test {
    use std::sync::{Arc, Mutex};

    use crate::{CatchResultExt, Context, Ctx, Error, Module, Result, Runtime};

    use super::{ImportAttributes, Loader, Resolver};

    struct TestResolver;

    impl Resolver for TestResolver {
        fn resolve<'js>(
            &mut self,
            _ctx: &Ctx<'js>,
            base: &str,
            name: &str,
            _attributes: Option<ImportAttributes<'js>>,
        ) -> Result<String> {
            if base == "loader" && name == "test" {
                Ok(name.into())
            } else {
                Err(Error::new_resolving_message(
                    base,
                    name,
                    "unable to resolve",
                ))
            }
        }
    }

    struct TestLoader;

    impl Loader for TestLoader {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            _attributes: Option<super::ImportAttributes<'js>>,
        ) -> Result<Module<'js>> {
            if name == "test" {
                Module::declare(
                    ctx.clone(),
                    "test",
                    r#"
                      export const n = 123;
                      export const s = "abc";
                    "#,
                )
            } else {
                Err(Error::new_loading_message(name, "unable to load"))
            }
        }
    }

    #[test]
    fn custom_loader() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(TestResolver, TestLoader);
        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "loader",
                r#"
                      import { n, s } from "test";
                      export default [n, s];
                    "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        })
    }

    #[test]
    #[should_panic(expected = "Error resolving module")]
    fn resolving_error() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(TestResolver, TestLoader);
        ctx.with(|ctx| {
            Module::evaluate(
                ctx.clone(),
                "loader",
                r#"
                      import { n, s } from "test_";
                    "#,
            )
            .catch(&ctx)
            .unwrap()
            .finish::<()>()
            .catch(&ctx)
            .expect("Unable to resolve");
        })
    }

    struct AttributeCapturingLoader {
        captured_type: Arc<Mutex<Option<String>>>,
    }

    impl Loader for AttributeCapturingLoader {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            attributes: Option<super::ImportAttributes<'js>>,
        ) -> Result<Module<'js>> {
            if let Some(attrs) = &attributes
                && let Ok(type_val) = attrs.get("type")
            {
                *self.captured_type.lock().unwrap() = type_val;
            }

            if name == "data" {
                Module::declare(ctx.clone(), name, "export default { value: 42 };")
            } else {
                Err(Error::new_loading_message(name, "module not found"))
            }
        }
    }

    struct IdentityResolver;

    impl Resolver for IdentityResolver {
        fn resolve<'js>(
            &mut self,
            _ctx: &Ctx<'js>,
            _base: &str,
            name: &str,
            _attributes: Option<ImportAttributes<'js>>,
        ) -> Result<String> {
            Ok(name.into())
        }
    }

    #[test]
    fn import_attributes_passed_to_loader() {
        let captured_type = Arc::new(Mutex::new(None));
        let loader = AttributeCapturingLoader {
            captured_type: captured_type.clone(),
        };

        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, loader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "test",
                r#"
                    import data from "data" with { type: "json" };
                    export default data;
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        });

        assert_eq!(*captured_type.lock().unwrap(), Some("json".to_string()));
    }

    #[test]
    fn import_attributes_none_when_not_provided() {
        let captured_type = Arc::new(Mutex::new(Some("initial".to_string())));
        let loader = AttributeCapturingLoader {
            captured_type: captured_type.clone(),
        };

        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, loader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "test",
                r#"
                    import data from "data";
                    export default data;
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        });

        assert_eq!(*captured_type.lock().unwrap(), Some("initial".to_string()));
    }

    struct TypeAwareLoader;

    impl Loader for TypeAwareLoader {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            attributes: Option<super::ImportAttributes<'js>>,
        ) -> Result<Module<'js>> {
            let module_type = if let Some(attrs) = &attributes {
                attrs.get_type()?
            } else {
                None
            };

            match (name, module_type.as_deref()) {
                ("config", Some("json")) => {
                    Module::declare(ctx.clone(), name, r#"export default {"format": "json"};"#)
                }
                ("config", Some("text")) => {
                    Module::declare(ctx.clone(), name, r#"export default "plain text";"#)
                }
                ("config", None) => Err(Error::new_loading_message(
                    name,
                    "config requires a type attribute",
                )),
                _ => Err(Error::new_loading_message(name, "unknown module")),
            }
        }
    }

    #[test]
    fn import_attributes_json_type() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, TypeAwareLoader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "test_json",
                r#"
                    import config from "config" with { type: "json" };
                    if (config.format !== "json") {
                        throw new Error("Expected format to be json");
                    }
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        });
    }

    #[test]
    fn import_attributes_text_type() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, TypeAwareLoader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "test_text",
                r#"
                    import config from "config" with { type: "text" };
                    if (config !== "plain text") {
                        throw new Error("Expected plain text");
                    }
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        });
    }

    #[test]
    #[should_panic(expected = "Error loading module")]
    fn import_attributes_missing_required() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, TypeAwareLoader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx.clone(),
                "test_missing",
                r#"
                    import config from "config";
                "#,
            )
            .catch(&ctx)
            .unwrap()
            .finish::<()>()
            .catch(&ctx)
            .expect("missing type attribute");
        });
    }

    struct KeysCapturingLoader {
        captured_keys: Arc<Mutex<Vec<String>>>,
    }

    impl Loader for KeysCapturingLoader {
        fn load<'js>(
            &mut self,
            ctx: &Ctx<'js>,
            name: &str,
            attributes: Option<super::ImportAttributes<'js>>,
        ) -> Result<Module<'js>> {
            if let Some(attrs) = &attributes {
                let keys: Vec<String> = attrs.keys().collect::<Result<Vec<_>>>().unwrap();
                *self.captured_keys.lock().unwrap() = keys;
            }

            if name == "data" {
                Module::declare(ctx.clone(), name, "export default { value: 42 };")
            } else {
                Err(Error::new_loading_message(name, "module not found"))
            }
        }
    }

    #[test]
    fn import_attributes_keys() {
        let captured_keys = Arc::new(Mutex::new(Vec::new()));
        let loader = KeysCapturingLoader {
            captured_keys: captured_keys.clone(),
        };

        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(IdentityResolver, loader);

        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "test",
                r#"
                    import data from "data" with { type: "json", encoding: "utf-8" };
                    export default data;
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        });

        let keys = captured_keys.lock().unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&"type".to_string()));
        assert!(keys.contains(&"encoding".to_string()));
    }
}
