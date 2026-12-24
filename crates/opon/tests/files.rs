//! Modules from files: at run time, compiled to a bundle, and embedded.
#![cfg(feature = "macro")]

use opon::{
    CatchResultExt, Context, Module, Runtime, embed,
    loader::{Bundle, Compile, FileResolver, Loader, Resolver, ScriptLoader},
};

fn check(resolver: impl Resolver + 'static, loader: impl Loader + 'static, main: &str) {
    let rt = Runtime::new().unwrap();
    rt.set_loader(resolver, loader);
    // Loaders work for more than one context.
    for _ in 0..2 {
        Context::full(&rt).unwrap().with(|ctx| {
            let source = format!("export {{ answer, name }} from '{main}'");
            let module = Module::declare(ctx.clone(), "test", source).unwrap();
            let (module, promise) = module.eval().catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
            assert_eq!(module.get::<_, i32>("answer").unwrap(), 42);
            assert_eq!(module.get::<_, String>("name").unwrap(), "opon");
        });
    }
}

fn resolver() -> FileResolver {
    FileResolver::default().with_path("tests/files")
}

#[test]
fn files() {
    check(resolver(), ScriptLoader::default(), "main.ts");
}

#[test]
fn compiled() {
    let compile = Compile::new();
    check(
        compile.resolver(resolver()),
        compile.loader(ScriptLoader::default()),
        "main.ts",
    );
    let names: Vec<String> = compile
        .bytecodes()
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(names.len(), 6, "{names:?}");
}

static BUNDLE: Bundle = embed! {
    "main": "tests/files/main.ts",
    "lib/math": "tests/files/lib/math.js",
    "lib/name.js": "tests/files/lib/name.js",
};

#[test]
fn embedded() {
    check(BUNDLE, BUNDLE, "main");
}
