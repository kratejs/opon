use opon::{ArrayBuffer, Context, Object, Runtime};

/// Both need the same lifetime.
fn mix<'js>(a: &ArrayBuffer<'js>, b: &ArrayBuffer<'js>) {
    a.as_object().set("t", b.clone()).unwrap();
}

fn main() {
    let ctx_1 = Context::full(&Runtime::new().unwrap()).unwrap();
    let ctx_2 = Context::full(&Runtime::new().unwrap()).unwrap();
    ctx_1.with(|ctx_1| {
        ctx_2.with(|ctx_2| {
            let a: Object = ctx_1.eval("new ArrayBuffer(8)").unwrap();
            let b: Object = ctx_2.eval("new ArrayBuffer(8)").unwrap();
            mix(a.as_array_buffer().unwrap(), b.as_array_buffer().unwrap());
        })
    })
}
