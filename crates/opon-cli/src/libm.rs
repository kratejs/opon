//! Two functions of the C library's mathematics that crates used here ask for.
//! Having them saves every process a library, which takes a quarter of a
//! megabyte. They choose sizes and levels, so the last bit does not matter.

#[unsafe(no_mangle)]
extern "C" fn log2(x: f64) -> f64 {
    opon_num::math::log2(x)
}
#[unsafe(no_mangle)]
extern "C" fn log2f(x: f32) -> f32 {
    opon_num::math::log2(x as f64) as f32
}
