//! `structuredClone`: written to bytes and read again.

use crate::dom_exception;
use crate::host::option;
use opon_vm::serialize::{ReadOptions, Refused, WriteOptions};
use opon_vm::typed_array::BufferData;
use opon_vm::{Args, List, Result, Runtime};

pub fn structured_clone(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_empty() {
        return rt.throw_type("The \"value\" argument must be specified");
    }
    let transfer = match option(rt, args.get(1), "transfer")? {
        Some(list) => rt.iterate_to_list(list)?,
        None => List::new(rt),
    };
    for (i, &value) in transfer.iter().enumerate() {
        let buffer = value.as_object().and_then(|o| o.data::<BufferData>());
        let message = match buffer {
            None => "Value not transferable",
            Some(b) if b.is_detached() || b.is_immutable() => {
                "An ArrayBuffer is detached and could not be cloned."
            }
            Some(_) if transfer[..i].contains(&value) => {
                "ArrayBuffer occurs in the transfer list more than once"
            }
            Some(_) => continue,
        };
        return dom_exception::throw(rt, "DataCloneError", message);
    }
    // Values that are their own copies.
    let value = args.get(0);
    if transfer.is_empty() && !value.is_object() && !value.is_symbol() {
        return Ok(value);
    }
    let options = WriteOptions {
        references: true,
        shared: true,
        clone: true,
        trusted: true,
    };
    let written = match rt.write_value(value, options) {
        Ok(written) => written,
        Err(Refused::Thrown(throw)) => return Err(throw),
        Err(Refused::Uncloneable(what)) => {
            return dom_exception::throw(
                rt,
                "DataCloneError",
                &format!("{what} could not be cloned."),
            );
        }
    };
    let copy = rt.read_value(
        &written.bytes,
        &written.shared,
        ReadOptions { references: true },
    )?;
    // The copy has the bytes; what is left is that the originals lose them.
    for &value in transfer.iter() {
        if let Some(mut buffer) = value.as_object().and_then(|o| o.data::<BufferData>()) {
            let len = buffer.len();
            buffer.detach();
            rt.forget_external(len);
        }
    }
    Ok(copy)
}
