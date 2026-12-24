use opon::{Context, Module, Runtime};

fn main() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        Module::load(ctx, b"anything").unwrap();
    });
}
