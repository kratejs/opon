//! Programs that the compiler must refuse. Run with the feature
//! `compile-tests`; the messages are those of one version of the compiler.
#![cfg(all(feature = "macro", feature = "compile-tests"))]

#[test]
fn refused() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile_fail/*.rs");
    // Some are refused for another reason when things must be `Send`.
    #[cfg(all(feature = "futures", not(feature = "parallel")))]
    t.compile_fail("tests/async_compile_fail/*.rs");
    #[cfg(all(feature = "futures", feature = "parallel"))]
    t.compile_fail("tests/async_parallel_compile_fail/*.rs");
}
