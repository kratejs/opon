//! Runtimes on threads of their own.

use opon_vm::Runtime;
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;

/// The collector looks at the stack from where the runtime was entered, which
/// can be right at the end of what there is.
#[test]
fn collects_at_the_end_of_a_stack() {
    fn run() {
        let mut rt = Runtime::new();
        rt.new_realm();
        rt.enter(|rt| {
            let source = Source::new("test", "[1, 2, 3].map(x => [x]).join()");
            let result = rt.eval_script(&source, &ScriptOptions::default());
            rt.collect();
            let text = result.expect("no error").as_string().expect("a string");
            assert_eq!(text.to_rust_string(), "1,2,3");
        });
    }
    for _ in 0..4 {
        std::thread::spawn(run).join().expect("no panic");
    }
}
