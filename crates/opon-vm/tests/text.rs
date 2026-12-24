//! `RegExp` and `String` take shortcuts while nothing is patched. The script
//! patches everything they rely on and checks that it shows.

use opon_vm::Runtime;
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;

#[test]
fn shortcuts_notice_patches() {
    let mut rt = Runtime::new();
    rt.new_realm();
    let source = Source::new("patched.js", include_bytes!("scripts/patched.js").to_vec());
    let result = rt.eval_script(&source, &ScriptOptions::default());
    let failures = rt.enter(|rt| {
        let value = result.unwrap_or_else(|_| rt.take_exception());
        rt.describe(value)
    });
    assert_eq!(failures, "\"\"");
}

/// Loops in Rust that never call back into JavaScript.
#[test]
fn long_matches_can_be_interrupted() {
    let endless =
        "class R extends RegExp { get flags() { return 'g' } }; 'x'.replace(new R('x'), '')";
    for text in ["/(a+)+b/.test('a'.repeat(60))", endless] {
        let mut rt = Runtime::new();
        rt.new_realm();
        let mut checks = 0;
        rt.hooks.interrupt = Some(Box::new(move || {
            checks += 1;
            checks > 3
        }));
        let source = Source::new("endless.js", text.as_bytes().to_vec());
        assert!(
            rt.eval_script(&source, &ScriptOptions::default()).is_err(),
            "{text}"
        );
    }
}
