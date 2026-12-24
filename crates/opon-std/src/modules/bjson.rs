//! `qjs:bjson`: values as bytes.

use super::{Export, Exports, function};
use crate::host::{array_buffer, slice};
use crate::script::{self, CompiledCode};
use opon_vm::serialize::{ReadOptions, Refused, WriteOptions};
use opon_vm::{Args, Result, Runtime, Value};

const BYTECODE: i32 = 1;
const REFERENCE: i32 = 1 << 3;
const STRIP_SOURCE: i32 = 1 << 4;
const STRIP_DEBUG: i32 = 1 << 5;

pub(super) const EXPORTS: Exports = &[
    ("read", function(read, 4)),
    ("write", function(write, 2)),
    ("READ_OBJ_BYTECODE", Export::Int(BYTECODE as i64)),
    ("READ_OBJ_REFERENCE", Export::Int(REFERENCE as i64)),
    ("WRITE_OBJ_BYTECODE", Export::Int(BYTECODE as i64)),
    ("WRITE_OBJ_REFERENCE", Export::Int(REFERENCE as i64)),
    ("WRITE_OBJ_STRIP_DEBUG", Export::Int(STRIP_DEBUG as i64)),
    ("WRITE_OBJ_STRIP_SOURCE", Export::Int(STRIP_SOURCE as i64)),
];

fn read(rt: &mut Runtime, args: &Args) -> Result {
    let position = rt.to_index(args.get(1))? as usize;
    let length = match args.get(2) {
        // quickjs-ng reads nothing then, which is of no use to anyone.
        Value::UNDEFINED => None,
        value => Some(rt.to_index(value)? as usize),
    };
    let flags = rt.to_int32(args.get(3))?;
    let (ptr, size) = array_buffer(rt, args.get(0))?;
    let length = length.unwrap_or(size.saturating_sub(position));
    if position.checked_add(length).is_none_or(|end| end > size) {
        return rt.throw_range("array buffer overflow");
    }
    // A copy: another thread may not change it, but a finalizer or a getter
    // that reading sets off could resize the buffer.
    // SAFETY: inside the buffer.
    let bytes = unsafe { slice(ptr.wrapping_add(position), length) }.to_vec();
    if script::is_compiled(&bytes) {
        if flags & BYTECODE == 0 {
            return rt.throw_syntax("no bytecode allowed");
        }
        return script::read_compiled(rt, &bytes);
    }
    rt.read_value(
        &bytes,
        &[],
        ReadOptions {
            references: flags & REFERENCE != 0,
        },
    )
}

fn write(rt: &mut Runtime, args: &Args) -> Result {
    let flags = rt.to_int32(args.get(1))?;
    let value = args.get(0);
    if let Some(code) = value.as_object().and_then(|o| o.data::<CompiledCode>()) {
        if flags & BYTECODE == 0 {
            return rt.throw_type("unsupported object class");
        }
        let strip_debug = flags & STRIP_DEBUG != 0;
        let bytes =
            script::write_compiled(&code, flags & STRIP_SOURCE != 0 || strip_debug, strip_debug);
        return Ok(rt.new_array_buffer(&bytes)?.into());
    }
    let options = WriteOptions {
        references: flags & REFERENCE != 0,
        ..WriteOptions::default()
    };
    match rt.write_value(value, options) {
        Ok(written) => Ok(rt.new_array_buffer(&written.bytes)?.into()),
        Err(Refused::Thrown(throw)) => Err(throw),
        Err(Refused::Uncloneable(what)) => rt.throw_type(&format!("cannot write {what}")),
    }
}
