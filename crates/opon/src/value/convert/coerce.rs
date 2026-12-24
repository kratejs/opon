use crate::{Ctx, FromJs, Result, StdString, String, Value, convert::Coerced};
use core::ops::{Deref, DerefMut};
use opon_vm as vm;

impl<T> AsRef<T> for Coerced<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T> AsMut<T> for Coerced<T> {
    fn as_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> Deref for Coerced<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Coerced<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Coerce a value to a string in the same way JavaScript would coerce values.
impl<'js> FromJs<'js> for Coerced<String<'js>> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let string = ctx.run(|rt| rt.to_string(value.as_js_value()))?;
        Ok(Coerced(String::from_js_value(ctx.clone(), string)))
    }
}

/// Coerce a value to a string in the same way JavaScript would coerce values.
impl<'js> FromJs<'js> for Coerced<StdString> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        <Coerced<String>>::from_js(ctx, value)
            .and_then(|string| string.to_string())
            .map(Coerced)
    }
}

macro_rules! coerce_impls {
	  ($($(#[$meta:meta])* $type:ident $func:expr,)*) => {
		    $(
            $(#[$meta])*
            impl<'js> FromJs<'js> for Coerced<$type> {
                fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                    let convert: fn(&mut vm::Runtime, vm::Value) -> vm::Result<$type> = $func;
                    ctx.run(|rt| convert(rt, value.as_js_value())).map(Coerced)
                }
            }
        )*
	  };
}

coerce_impls! {
    /// Coerce a value to a `i32` in the same way JavaScript would coerce values
    i32 |rt, v| rt.to_int32(v),
    /// Coerce a value to a `i64` in the same way JavaScript would coerce values
    i64 |rt, v| match v.is_bigint() {
        true => Ok(wrapping_i64(vm::bigint::int(v))),
        false => Ok(rt.to_integer(v)? as i64),
    },
    /// Coerce a value to a `u64` in the same way JavaScript would coerce values
    u64 |rt, v| rt.to_index(v),
    /// Coerce a value to a `f64` in the same way JavaScript would coerce values
    f64 |rt, v| rt.to_number(v),
}

/// Coerce a value to a `bool` in the same way JavaScript would coerce values
impl<'js> FromJs<'js> for Coerced<bool> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Ok(Coerced(vm::convert::to_boolean(value.as_js_value())))
    }
}

fn wrapping_i64(n: vm::num::Int) -> i64 {
    let low = n.limbs.first().copied().unwrap_or(0) as i64;
    if n.negative { low.wrapping_neg() } else { low }
}
