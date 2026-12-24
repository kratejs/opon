use opon_vm::bigint;

use crate::{Ctx, Error, Result, StdString, Value};

/// Rust representation of a JavaScript big int.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct BigInt<'js>(pub(crate) Value<'js>);

impl<'js> BigInt<'js> {
    pub fn from_i64(ctx: Ctx<'js>, v: i64) -> Result<Self> {
        let value = ctx.make(|rt| bigint::from_i64(rt, v))?;
        Ok(BigInt(Value::from_js_value(ctx, value)))
    }

    pub fn from_u64(ctx: Ctx<'js>, v: u64) -> Result<Self> {
        let value = ctx.make(|rt| bigint::from_u64(rt, v))?;
        Ok(BigInt(Value::from_js_value(ctx, value)))
    }

    pub fn to_i64(self) -> Result<i64> {
        bigint::to_i64(self.as_js_value()).ok_or(Error::Unknown)
    }

    /// Parses decimal digits, or hexadecimal ones and the like after `0x`.
    pub fn from_str(ctx: Ctx<'js>, digits: &str) -> Result<Self> {
        let rt = ctx.rt();
        let text = rt.new_string(digits);
        match bigint::parse(rt, text) {
            Some(value) => Ok(BigInt(Value::from_js_value(ctx, value))),
            None => Err(Error::new_into_js("string", "big_int")),
        }
    }

    /// The decimal digits.
    pub fn to_std_string(&self) -> StdString {
        match bigint::to_string(self.ctx().rt(), self.as_js_value(), 10) {
            Ok(text) => text.to_rust_string(),
            Err(_) => {
                self.ctx().catch();
                StdString::new()
            }
        }
    }
}
#[cfg(test)]
mod test {
    use crate::*;
    #[test]
    fn from_javascript() {
        test_with(|ctx| {
            let s: BigInt = ctx.eval(format!("{}n", i64::MAX)).unwrap();
            assert_eq!(s.to_i64().unwrap(), i64::MAX);
        })
    }

    #[test]
    fn to_javascript() {
        test_with(|ctx| {
            let bigint = BigInt::from_i64(ctx.clone(), i64::MAX).unwrap();
            let func: Function = ctx
                .eval(format!(
                    "x => {{
                if( x != {}n){{
                    throw 'error'
                }}
            }}",
                    i64::MAX
                ))
                .unwrap();
            func.call::<_, ()>((bigint,)).unwrap();
        })
    }
}
