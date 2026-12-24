//! `js_stream`: a stream whose reading and writing is done by JavaScript, for
//! native code that reads and writes streams, such as TLS over any `Duplex`.

use crate::stream::{self, Ops, Stream, Written};
use crate::support::{Binding, call_method, int_arg, object_arg, push, slice_of};
use crate::uv;
use crate::wrap::{self, Parent};
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "js_stream",
    init,
};

const OPS: Ops = Ops {
    read_start: |rt, object| ask(rt, object, "onreadstart", &[]),
    read_stop: |rt, object| ask(rt, object, "onreadstop", &[]),
    write: |rt, object, given, chunks| {
        let request = stream::write_request(rt, given);
        let list = rt.new_array_from(&[]);
        for chunk in chunks {
            match crate::support::new_buffer(rt, chunk) {
                Ok(buffer) => push(rt, list, buffer.into()),
                Err(_) => {
                    crate::errors::report_uncaught(rt);
                    return Written::Failed(-libc::ENOMEM);
                }
            }
        }
        match ask(rt, object, "onwrite", &[request.into(), list.into()]) {
            0 => Written::Later(request),
            error => Written::Failed(error),
        }
    },
    shutdown: |rt, object, request| ask(rt, object, "onshutdown", &[request.into()]),
};

/// Calls a method that returns an error or 0.
fn ask(rt: &mut Runtime, object: Object, name: &str, args: &[Value]) -> i32 {
    // It is called in the middle of something, so no ticks run after it.
    let answer = call_method(rt, object, name, args).and_then(|answer| rt.to_int32(answer));
    answer.unwrap_or_else(|_| {
        crate::errors::report_uncaught(rt);
        -libc::EPROTO
    })
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let class = wrap::define_class(
        rt,
        target,
        "JSStream",
        Parent::Async,
        |rt, args| wrap::construct_request(rt, args, "JSSTREAM", Stream::with_ops(OPS, ())),
        &[
            ("finishWrite", finish),
            ("finishShutdown", finish),
            ("readBuffer", |rt, args| {
                let object = stream::this(rt, args)?;
                let Some(bytes) = slice_of(args.get(0)) else {
                    return rt.throw_type("argument 1 must be a buffer");
                };
                // Whoever reads it may run code that changes the buffer.
                let bytes = bytes.to_vec();
                stream::deliver(rt, object, Ok(&bytes));
                Ok(Value::UNDEFINED)
            }),
            ("emitEOF", |rt, args| {
                let object = stream::this(rt, args)?;
                stream::deliver(rt, object, Err(uv::EOF));
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    stream::add_methods(rt, class);
    Ok(())
}

/// (request, status)
fn finish(rt: &mut Runtime, args: &Args) -> Result {
    let object = stream::this(rt, args)?;
    let request = object_arg(rt, args, 0)?;
    stream::finish_request(rt, object, request, int_arg(args, 1));
    Ok(Value::UNDEFINED)
}
