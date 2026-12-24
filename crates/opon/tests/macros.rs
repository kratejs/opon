//! What the macros make, with every kind of argument they take.
#![cfg(feature = "macro")]

macro_rules! pass {
    ($($name:ident = $path:literal,)*) => {$(
        #[allow(dead_code)]
        #[path = $path]
        mod $name;
        #[test]
        fn $name() {
            let _ = $name::main();
        }
    )*};
}
pass! {
    pass_class = "macros/pass_class.rs",
    pass_convert = "macros/pass_convert.rs",
    pass_exotic = "macros/pass_exotic.rs",
    pass_method = "macros/pass_method.rs",
    pass_module = "macros/pass_module.rs",
    pass_nested_class = "macros/pass_nested_class.rs",
    pass_trace = "macros/pass_trace.rs",
}
