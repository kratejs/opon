use opon::{Context, Runtime, Value};

fn main() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let mut kept: Option<Value> = None;
    ctx.with(|ctx| {
        kept = Some(ctx.globals().into_value());
    });
}
