use opon::{Context, Function, Runtime};

fn main() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    {
        let short = String::from("gone before the function is");
        ctx.with(|ctx| {
            let f = Function::new(ctx.clone(), || short.len()).unwrap();
            ctx.globals().set("f", f).unwrap();
        });
    }
    ctx.with(|ctx| ctx.eval::<usize, _>("f()").unwrap());
}
