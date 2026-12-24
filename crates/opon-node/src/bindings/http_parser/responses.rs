//! `ResponseParser`: what undici (`fetch`, `WebSocket`, `EventSource`) needs
//! of llhttp. Upstream it has a WebAssembly build of that; a patch makes it
//! use this instead. The names of the callbacks and the numbers of the errors
//! are undici's.

use super::machine::{Event, Kind as MessageKind, Machine};
use crate::support::{new_target_prototype, object_arg, slice_of};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData};
use opon_vm::typed_array::Element;
use opon_vm::{Args, Object, Result, Runtime, Value};

struct Responses {
    machine: Machine,
    /// Where in the last input it stopped.
    position: usize,
    reason: Option<&'static str>,
    is_running: bool,
}
impl NativeData for Responses {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

const OK: i32 = 0;
const PAUSED: i32 = 21;
const PAUSED_UPGRADE: i32 = 22;
/// CB_HEADERS_COMPLETE, for want of one for all of them.
const CALLBACK_FAILED: i32 = 17;
/// llhttp's numbers for errors.
fn number(code: &str) -> i32 {
    match code {
        "STRICT" => 2,
        "LF_EXPECTED" => 3,
        "UNEXPECTED_CONTENT_LENGTH" => 4,
        "CLOSED_CONNECTION" => 5,
        "INVALID_METHOD" => 6,
        "INVALID_URL" => 7,
        "INVALID_CONSTANT" => 8,
        "INVALID_VERSION" => 9,
        "INVALID_HEADER_TOKEN" => 10,
        "INVALID_CONTENT_LENGTH" => 11,
        "INVALID_CHUNK_SIZE" => 12,
        "INVALID_STATUS" => 13,
        "INVALID_EOF_STATE" => 14,
        "INVALID_TRANSFER_ENCODING" => 15,
        "PAUSED_H2_UPGRADE" => 23,
        "CR_EXPECTED" => 25,
        "UNEXPECTED_SPACE" => 30,
        _ => 1,
    }
}

pub fn define(rt: &mut Runtime, target: Object) {
    let class = crate::support::class(
        rt,
        "ResponseParser",
        None,
        construct,
        &[
            ("execute", |rt, args| {
                let parser = this(rt, args)?;
                let owner = object_arg(rt, args, 0)?;
                execute(rt, parser, owner, args.get(1))
            }),
            ("finish", |rt, args| {
                let mut parser = this(rt, args)?;
                let owner = object_arg(rt, args, 0)?;
                parser.reason = None;
                match parser.machine.finish() {
                    Ok(false) => Ok(OK.into()),
                    Ok(true) => {
                        let answer = call(rt, owner, "onMessageComplete", &[])?;
                        Ok(if matches!(answer, OK | PAUSED) {
                            answer
                        } else {
                            CALLBACK_FAILED
                        }
                        .into())
                    }
                    Err(error) => {
                        parser.reason = Some(error.reason);
                        Ok(number(error.code).into())
                    }
                }
            }),
            ("position", |rt, args| Ok(this(rt, args)?.position.into())),
            ("reason", |rt, args| {
                let reason = this(rt, args)?.reason;
                Ok(rt.string_value(reason.unwrap_or_default()))
            }),
        ],
    );
    crate::support::set(rt, target, "ResponseParser", class.into());
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let proto = new_target_prototype(rt, args)?;
    let machine = Machine::new(MessageKind::Response, 0);
    Ok(rt
        .new_native(
            Some(proto),
            Responses {
                machine,
                position: 0,
                reason: None,
                is_running: false,
            },
        )
        .into())
}
fn this(rt: &mut Runtime, args: &Args) -> Result<Data<Responses>> {
    match args.this.as_object().and_then(|o| o.data::<Responses>()) {
        Some(parser) => Ok(parser),
        None => rt.throw_type("Illegal invocation"),
    }
}

fn call(rt: &mut Runtime, owner: Object, name: &str, args: &[Value]) -> Result<i32> {
    let answer = crate::support::call_method(rt, owner, name, args)?;
    rt.to_int32(answer)
}

/// Reads a chunk, a `Buffer`, and calls methods of `owner`. Returns 0 or the
/// number of an error; `PAUSED` if a callback wanted that.
fn execute(rt: &mut Runtime, mut parser: Data<Responses>, owner: Object, chunk: Value) -> Result {
    if parser.is_running {
        return rt.throw_type("the parser is running");
    }
    let Some(bytes) = slice_of(chunk) else {
        return rt.throw_type("argument 2 must be a buffer");
    };
    // The callbacks may change or detach what they get parts of.
    let data = bytes.to_vec();
    parser.is_running = true;
    let result = run(rt, parser, owner, chunk, &data);
    parser.is_running = false;
    result.map(Into::into)
}

fn run(
    rt: &mut Runtime,
    mut parser: Data<Responses>,
    owner: Object,
    chunk: Value,
    data: &[u8],
) -> Result<i32> {
    parser.reason = None;
    let mut at = 0;
    loop {
        let event = parser.machine.next(data, &mut at);
        parser.position = at;
        let answer = match event {
            Event::End => return Ok(OK),
            Event::Upgrade => return Ok(PAUSED_UPGRADE),
            Event::Failed => {
                let error = parser.machine.error().expect("it failed");
                parser.reason = Some(error.reason);
                return Ok(number(error.code));
            }
            Event::MessageBegin => call(rt, owner, "onMessageBegin", &[])?,
            Event::Status(span) => part(
                rt,
                owner,
                "onStatus",
                chunk,
                &data[span.clone()],
                span.start,
            )?,
            Event::Field(span) => part(
                rt,
                owner,
                "onHeaderField",
                chunk,
                &data[span.clone()],
                span.start,
            )?,
            Event::Value(span) => part(
                rt,
                owner,
                "onHeaderValue",
                chunk,
                &data[span.clone()],
                span.start,
            )?,
            Event::Body(span) => part(rt, owner, "onBody", chunk, &data[span.clone()], span.start)?,
            Event::HeadersComplete => {
                let machine = &parser.machine;
                let args = [
                    (machine.status as i32).into(),
                    machine.upgrade.into(),
                    machine.should_keep_alive().into(),
                ];
                match call(rt, owner, "onHeadersComplete", &args)? {
                    1 => {
                        parser.machine.skip_body();
                        0
                    }
                    2 => {
                        parser.machine.expect_upgrade();
                        0
                    }
                    answer => answer,
                }
            }
            Event::MessageComplete => call(rt, owner, "onMessageComplete", &[])?,
            Event::Url(_)
            | Event::ChunkHeader
            | Event::ChunkExtension(_)
            | Event::ChunkComplete => 0,
        };
        match answer {
            0 => {}
            PAUSED => return Ok(PAUSED),
            _ => {
                parser.reason = Some("A callback failed");
                return Ok(CALLBACK_FAILED);
            }
        }
    }
}

/// Calls a method with a part of the chunk, which shares its memory.
fn part(
    rt: &mut Runtime,
    owner: Object,
    name: &str,
    chunk: Value,
    bytes: &[u8],
    start: usize,
) -> Result<i32> {
    let view = chunk.as_object().and_then(opon_vm::typed_array::view);
    let shared = match view {
        // Not if a callback has detached or shrunk it since.
        Some(view)
            if slice_of(chunk)
                .is_some_and(|all| all.get(start..start + bytes.len()) == Some(bytes)) =>
        {
            let proto = crate::env::env(rt).buffer_prototype.as_object();
            let proto = proto
                .unwrap_or_else(|| rt.intrinsic(opon_vm::realm::Intrinsic::Uint8ArrayPrototype));
            let (buffer, offset) = (view.buffer, view.offset + start);
            rt.new_typed_array(proto, Element::Uint8, buffer, offset, Some(bytes.len()))
                .into()
        }
        _ => crate::support::new_buffer(rt, bytes)?.into(),
    };
    call(rt, owner, name, &[shared])
}
