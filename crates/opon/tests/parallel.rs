//! Runtimes that are shared between threads.
#![cfg(feature = "parallel")]

use opon::{
    AsyncContext, AsyncRuntime, Context, Function, Object, Persistent, Promise, Runtime, Value,
    prelude::*,
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

#[test]
fn many_threads_one_context() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    ctx.with(|ctx| {
        ctx.globals()
            .set(
                "count",
                Func::from(move || count.fetch_add(1, Ordering::Relaxed)),
            )
            .unwrap();
        ctx.eval::<(), _>("globalThis.log = []").unwrap();
    });
    thread::scope(|scope| {
        for t in 0..4 {
            let (ctx, rt) = (&ctx, &rt);
            scope.spawn(move || {
                for i in 0..50 {
                    let source = format!("count(); log.push({{ t: {t}, i: {i} }}); log.length");
                    let n: usize = ctx.with(|ctx| ctx.eval(source)).unwrap();
                    assert!(n > 0);
                    if i % 20 == 0 {
                        rt.run_gc();
                    }
                }
            });
        }
    });
    assert_eq!(calls.load(Ordering::Relaxed), 200);
    ctx.with(|ctx| assert_eq!(ctx.eval::<usize, _>("log.length").unwrap(), 200));
}

/// Cloning and dropping persistent values and contexts needs no lock.
#[test]
fn persistent_values_cross_threads() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let saved: Vec<Persistent<Function<'static>>> = ctx.with(|ctx| {
        (0..100)
            .map(|i| Persistent::<Function>::save(&ctx, ctx.eval(format!("() => {i}")).unwrap()))
            .collect()
    });
    thread::scope(|scope| {
        for _ in 0..4 {
            let (saved, ctx) = (saved.clone(), ctx.clone());
            scope.spawn(move || {
                for (i, f) in saved.into_iter().enumerate() {
                    let copy = f.clone();
                    drop(f);
                    if i % 3 == 0 {
                        let n: usize = ctx
                            .with(|ctx| copy.restore(&ctx).unwrap().call(()))
                            .unwrap();
                        assert_eq!(n, i);
                    }
                }
            });
        }
        let rt = &rt;
        scope.spawn(move || (0..20).for_each(|_| rt.run_gc()));
    });
    // The runtime ends here, and the values in another thread.
    let last = saved;
    drop((ctx, rt));
    thread::spawn(move || drop(last)).join().unwrap();
}

/// Values can be sent, but not used without the lock.
#[test]
fn values_know_their_thread() {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        let object: Object = ctx.eval("({ n: 1 })").unwrap();
        let mine = object.clone();
        thread::scope(|scope| {
            let result = scope.spawn(move || {
                let used = catch_unwind(AssertUnwindSafe(|| object.get::<_, i32>("n").unwrap()));
                let cloned = catch_unwind(AssertUnwindSafe(|| object.clone()));
                // And dropped here.
                (used.is_err(), cloned.is_err())
            });
            assert_eq!(result.join().unwrap(), (true, true));
        });
        assert_eq!(mine.get::<_, i32>("n").unwrap(), 1);
        ctx.run_gc();
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn futures_move_between_threads() {
    let rt = AsyncRuntime::new().unwrap();
    let ctx = AsyncContext::full(&rt).await.unwrap();
    tokio::spawn(rt.drive());
    ctx.with(|ctx| {
        let sleep = |ms: u64| async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            ms
        };
        ctx.globals()
            .set("sleep", Func::from(Async(sleep)))
            .unwrap();
    })
    .await;
    let tasks: Vec<_> = (0..20u64)
        .map(|i| {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let work = ctx.async_with(async move |ctx| {
                    let source = format!("(async () => {{ let s = 0; for (let k = 0; k < 5; k++) s += await sleep({}); return s }})()", i % 4);
                    let promise: Promise = ctx.eval(source).unwrap();
                    let value: Value = promise.into_future().await.unwrap();
                    tokio::task::yield_now().await;
                    value.get::<u64>().unwrap()
                });
                work.await.unwrap()
            })
        })
        .collect();
    for (i, task) in tasks.into_iter().enumerate() {
        assert_eq!(task.await.unwrap(), i as u64 % 4 * 5);
    }
    // Given up while it holds values.
    for _ in 0..10 {
        let ctx = ctx.clone();
        let task = tokio::spawn(async move {
            let work = ctx.async_with(async |ctx| {
                let value: Value = ctx.eval("({ big: 'x'.repeat(100) })").unwrap();
                std::future::pending::<()>().await;
                drop(value);
            });
            let _ = tokio::time::timeout(std::time::Duration::from_millis(2), work).await;
        });
        task.await.unwrap();
        rt.run_gc().await;
    }
}
