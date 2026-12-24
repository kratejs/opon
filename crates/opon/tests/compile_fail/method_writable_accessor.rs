use opon::{class::Trace, JsLifetime};

#[derive(Trace, JsLifetime, Default)]
#[opon::class]
struct Test {
    #[qjs(skip_trace)]
    value: u32,
}

#[opon::methods]
impl Test {
    #[qjs(get, writable)]
    fn value(&self) -> u32 {
        self.value
    }
}

fn main() {}
