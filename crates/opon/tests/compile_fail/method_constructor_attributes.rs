use opon::{class::Trace, JsLifetime};

#[derive(Trace, JsLifetime, Default)]
#[opon::class]
struct Test {
    #[qjs(skip_trace)]
    value: u32,
}

#[opon::methods]
impl Test {
    #[qjs(constructor, enumerable)]
    fn new() -> Self {
        Test { value: 0 }
    }
}

fn main() {}
