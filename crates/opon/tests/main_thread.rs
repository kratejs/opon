//! The main thread's stack grows as it is used, and how far it may is not what
//! every C library says: musl tells how much is there so far. So this test has
//! no harness, which would run it on another thread.

use opon::{Context, Runtime};

fn main() {
    for size in [None, Some(768 << 10), Some(6 << 20), Some(1 << 30)] {
        let rt = Runtime::new().unwrap();
        if let Some(size) = size {
            rt.set_max_stack_size(size);
        }
        let ctx = Context::full(&rt).unwrap();
        let wanted = size.unwrap_or(1 << 20);
        ctx.with(|ctx| {
            let deep: i32 = ctx
                .eval("(function f(n) { return n ? 1 + [n].map(() => f(n - 1))[0] : 0 })(300)")
                .unwrap();
            assert_eq!(deep, 300);
            // To the end of what there is, through native code: an error, not a
            // crash, even if more is wanted than the system gives.
            let levels: i32 = ctx
                .eval(
                    "let levels = 0; const down = () => { levels++; return String({ toString: down }); };
                     try { down(); levels = -1; } catch (e) { if (!(e instanceof RangeError)) throw e; }
                     levels",
                )
                .unwrap();
            println!("{wanted} bytes: {levels} levels");
            assert!(levels > 200, "{levels} levels in {wanted} bytes");
        });
    }
    println!("main_thread: ok");
}
