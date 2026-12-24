//! What the engine asks when it needs a module.

use crate::{Error, result::callback};
use opon_vm::{
    self as vm,
    module::{ImportRequest, Loaded},
};
use std::rc::Rc;

#[cfg(feature = "loader")]
use crate::{
    Ctx, Module, Object, Result,
    loader::{ImportAttributes, Loader, Resolver},
};
#[cfg(feature = "loader")]
use std::cell::RefCell;

/// Without a loader, only modules that were declared can be imported.
pub(crate) struct ModuleHost {
    #[cfg(feature = "loader")]
    loader: Option<RefCell<(Box<dyn Resolver>, Box<dyn Loader>)>>,
}

impl ModuleHost {
    pub fn new() -> Rc<Self> {
        Rc::new(ModuleHost {
            #[cfg(feature = "loader")]
            loader: None,
        })
    }

    #[cfg(feature = "loader")]
    pub fn with_loader<R, L>(resolver: R, loader: L) -> Rc<Self>
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        Rc::new(ModuleHost {
            loader: Some(RefCell::new((Box::new(resolver), Box::new(loader)))),
        })
    }
}

/// `name` relative to the directory of `base` if it starts with a dot.
pub(crate) fn resolve_simple(base: &str, name: &str) -> String {
    if !name.starts_with('.') {
        return name.to_string();
    }
    let mut path: Vec<&str> = base.split('/').collect();
    path.pop();
    for part in name.split('/') {
        match part {
            "." | "" => {}
            ".." if path.last().is_some_and(|p| !matches!(*p, ".." | "" | ".")) => {
                path.pop();
            }
            _ => path.push(part),
        }
    }
    path.retain(|p| *p != ".");
    path.join("/")
}

#[cfg(feature = "loader")]
fn attributes<'js>(
    ctx: &Ctx<'js>,
    list: &[(String, String)],
) -> Result<Option<ImportAttributes<'js>>> {
    if list.is_empty() {
        return Ok(None);
    }
    let object = Object::new_proto(ctx.clone(), None)?;
    for (name, value) in list {
        object.set(name.as_str(), value.as_str())?;
    }
    Ok(Some(ImportAttributes(object)))
}

/// Resolvers and loaders are borrowed mutably while they run.
#[cfg(feature = "loader")]
fn busy(name: &str) -> Error {
    Error::new_loading_message(
        name,
        "the loader is in use: it cannot import modules itself",
    )
}

impl vm::module::ModuleHost for ModuleHost {
    fn resolve(&self, rt: &mut vm::Runtime, request: &ImportRequest) -> vm::Result<String> {
        let base = request.referrer.unwrap_or("");
        #[cfg(feature = "std")]
        if let Some(key) = crate::std_modules::resolve(request.specifier) {
            return Ok(key.to_string());
        }
        #[cfg(feature = "loader")]
        if let Some(loader) = &self.loader {
            return callback(rt, |ctx| {
                let mut loader = loader
                    .try_borrow_mut()
                    .map_err(|_| busy(request.specifier))?;
                let attributes = attributes(ctx, request.attributes)?;
                loader.0.resolve(ctx, base, request.specifier, attributes)
            });
        }
        let _ = rt;
        Ok(resolve_simple(base, request.specifier))
    }

    fn load(
        &self,
        rt: &mut vm::Runtime,
        key: &str,
        attrs: &[(String, String)],
    ) -> vm::Result<Loaded> {
        #[cfg(feature = "loader")]
        if let Some(loader) = &self.loader {
            return callback(rt, |ctx| {
                let mut loader = loader.try_borrow_mut().map_err(|_| busy(key))?;
                let module: Module = loader.1.load(ctx, key, attributes(ctx, attrs)?)?;
                Ok(Loaded::Module(module.raw()))
            });
        }
        let _ = attrs;
        callback(rt, |ctx| {
            let message = format!("could not load module '{key}': there is no loader");
            Err::<Loaded, Error>(crate::Exception::throw_reference(ctx, &message))
        })
    }

    /// What an attribute means is up to the loader.
    fn supports_attribute(&self, name: &str) -> bool {
        #[cfg(feature = "loader")]
        if self.loader.is_some() {
            return true;
        }
        name == "type"
    }
}

#[cfg(test)]
mod test {
    use super::resolve_simple;

    #[test]
    fn simple_names() {
        for (base, name, expected) in [
            ("a/b.js", "c", "c"),
            ("a/b.js", "./c", "a/c"),
            ("a/b.js", "../c", "c"),
            ("b.js", "../c", "../c"),
            ("/x/y/b.js", "./../c/./d", "/x/c/d"),
            ("", "./c", "c"),
        ] {
            assert_eq!(resolve_simple(base, name), expected, "{name} from {base}");
        }
    }
}
