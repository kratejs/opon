//! `zlib`: streams of deflate, brotli and zstd, and `crc32`.
//!
//! The library gives a piece of input and room for output, and is told how
//! much of either is left. Asynchronous work never touches memory that
//! JavaScript has: it reads a copy, and its output is copied back afterwards.

use super::bytes;
use crate::support::{Binding, methods, set_string, throw_code, throw_plain};
use crate::wrap::{self, Parent, WrapState};
use opon_node_crypto::compress::{
    BrotliDecoder, BrotliEncoder, Codec, CodecError, Progress, Zlib, ZlibMode, ZlibOptions,
    ZstdCompress, ZstdDecompress, crc32,
};
use opon_vm::error::ErrorKind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::typed_array::{self, Element};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::Arc;

pub static BINDING: Binding = Binding { name: "zlib", init };

const ZLIB_VERSION: &str = "1.3.2.1-motley";
const BROTLI_DECODE: u32 = 8;
const BROTLI_ENCODE: u32 = 9;
/// What a write may return at most, so that a wrong number cannot exhaust the
/// memory: the library's chunks are far smaller, and it asks again.
const MAX_PIECE: usize = 1 << 28;

enum Engine {
    /// Before `init`.
    None,
    Zlib(Box<Zlib>),
    Other(Box<dyn Codec + Send>),
    /// A thread has it.
    Away,
    Closed,
}
impl Engine {
    fn codec(&mut self) -> Option<&mut dyn Codec> {
        match self {
            Engine::Zlib(zlib) => Some(&mut **zlib),
            Engine::Other(codec) => Some(&mut **codec),
            _ => None,
        }
    }
}

/// The input of a write whose output did not fit. The library goes on with the
/// rest of it, which need not be copied again for each piece of output.
struct Rest {
    from: Value,
    data: Arc<Vec<u8>>,
    /// Where `data` begins in `from`, and how far it has been used.
    start: usize,
    used: usize,
}

struct Stream {
    mode: u32,
    engine: Engine,
    /// `[availableOut, availableIn]` for the library.
    result: Value,
    callback: Value,
    rest: Option<Rest>,
    close_later: bool,
}
impl WrapState for Stream {
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.result, self.callback]);
        if let Some(rest) = &self.rest {
            marker.value(rest.from);
        }
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    for (name, init) in [
        ("Zlib", init_zlib as NativeFn),
        ("BrotliEncoder", init_brotli),
        ("BrotliDecoder", init_brotli),
        ("ZstdCompress", init_zstd::<true>),
        ("ZstdDecompress", init_zstd::<false>),
    ] {
        let list: &[(&str, NativeFn)] = &[
            ("init", init),
            ("write", write::<true>),
            ("writeSync", write::<false>),
            ("params", params),
            ("reset", reset),
            ("close", close),
        ];
        wrap::define_class(rt, target, name, Parent::Async, construct, list);
    }
    methods(
        rt,
        target,
        &[("crc32", |rt, args| {
            let Some(data) = bytes::borrow_or_text(args.get(0)) else {
                return rt
                    .throw_type("The \"data\" argument must be a string or an ArrayBufferView");
            };
            let value = rt.to_uint32(args.get(1))?;
            Ok(Value::number(crc32(&data, value) as f64))
        })],
    );
    set_string(rt, target, "ZLIB_VERSION", ZLIB_VERSION);
    Ok(())
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return crate::support::illegal(rt);
    }
    let mode = rt.to_uint32(args.get(0))?;
    wrap::construct_request(
        rt,
        args,
        "ZLIB",
        Stream {
            mode,
            engine: Engine::None,
            result: Value::UNDEFINED,
            callback: Value::UNDEFINED,
            rest: None,
            close_later: false,
        },
    )
}

fn this<'a>(rt: &mut Runtime, args: &Args) -> Result<(Object, &'a mut Stream)> {
    let stream = wrap::state::<Stream>(rt, args.this)?;
    Ok((args.this.as_object().expect("it has a state"), stream))
}

/// Keeps where results go and what is called afterwards.
fn prepare(rt: &mut Runtime, stream: &mut Stream, result: Value, callback: Value) -> Result<()> {
    let is_fit = result
        .as_object()
        .and_then(typed_array::view)
        .is_some_and(|v| v.element == Element::Uint32 && v.length >= 2);
    if !is_fit || !is_callable(callback) {
        return rt.throw_type("init: a Uint32Array and a function are needed");
    }
    if !matches!(stream.engine, Engine::None) {
        return throw_plain(rt, "zlib stream is initialized already");
    }
    stream.result = result;
    stream.callback = callback;
    Ok(())
}

fn dictionary(rt: &mut Runtime, value: Value) -> Result<Vec<u8>> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    match bytes::copy(value) {
        Some(bytes) => Ok(bytes),
        None => throw_code(
            rt,
            ErrorKind::Type,
            "ERR_INVALID_ARG_TYPE",
            "dictionary must be an ArrayBufferView if provided",
        ),
    }
}
/// The numbers of a `Uint32Array`.
fn numbers(rt: &mut Runtime, value: Value) -> Result<Vec<u32>> {
    let is_fit = value
        .as_object()
        .and_then(typed_array::view)
        .is_some_and(|v| v.element == Element::Uint32 && v.length <= 4096);
    match bytes::borrow(value).filter(|_| is_fit) {
        Some(bytes) => Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_ne_bytes(*b))
            .collect()),
        None => rt.throw_type("init: parameters must be a Uint32Array"),
    }
}

/// `init(windowBits, level, memLevel, strategy, result, callback, dictionary,
/// rejectGarbageAfterEnd)`
fn init_zlib(rt: &mut Runtime, args: &Args) -> Result {
    let (_, stream) = this(rt, args)?;
    let window_bits = rt.to_int32(args.get(0))?;
    let level = rt.to_int32(args.get(1))?;
    let mem_level = rt.to_int32(args.get(2))?;
    let strategy = rt.to_int32(args.get(3))?;
    let Some(mode) = ZlibMode::from_number(stream.mode) else {
        return rt.throw_type("Bad argument");
    };
    // The library has checked these; zlib must not see anything else.
    let decompresses = matches!(
        mode,
        ZlibMode::Inflate | ZlibMode::Gunzip | ZlibMode::InflateRaw | ZlibMode::Unzip
    );
    let bits_fit = (8..=15).contains(&window_bits) || window_bits == 0 && decompresses;
    if !bits_fit
        || !(-1..=9).contains(&level)
        || !(1..=9).contains(&mem_level)
        || !(0..=4).contains(&strategy)
    {
        return throw_code(
            rt,
            ErrorKind::Range,
            "ERR_OUT_OF_RANGE",
            "invalid zlib parameters",
        );
    }
    prepare(rt, stream, args.get(4), args.get(5))?;
    let options = ZlibOptions {
        window_bits,
        level,
        mem_level,
        strategy,
        dictionary: bytes::copy(args.get(6)).unwrap_or_default(),
        reject_garbage_after_end: args.get(7) == Value::TRUE,
    };
    stream.engine = Engine::Zlib(Box::new(Zlib::new(mode, options)));
    Ok(Value::UNDEFINED)
}

/// `init(params, result, callback, dictionary)`
fn init_brotli(rt: &mut Runtime, args: &Args) -> Result {
    let (_, stream) = this(rt, args)?;
    prepare(rt, stream, args.get(1), args.get(2))?;
    let dictionary = dictionary(rt, args.get(3))?;
    let params = numbers(rt, args.get(0))?;
    let codec: std::result::Result<Box<dyn Codec + Send>, _> = match stream.mode {
        BROTLI_ENCODE => BrotliEncoder::new(&params, &dictionary).map(|c| Box::new(c) as _),
        BROTLI_DECODE => BrotliDecoder::new(&params, &dictionary).map(|c| Box::new(c) as _),
        _ => return rt.throw_type("Bad argument"),
    };
    match codec {
        Ok(codec) => stream.engine = Engine::Other(codec),
        Err(_) => return init_failed(rt, "Initialization failed"),
    }
    Ok(Value::UNDEFINED)
}

/// `init(params, pledgedSrcSize, result, callback, dictionary,
/// rejectGarbageAfterEnd)`
fn init_zstd<const COMPRESS: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let (_, stream) = this(rt, args)?;
    prepare(rt, stream, args.get(2), args.get(3))?;
    let size = args.get(1);
    let pledged = if size.is_undefined() {
        None
    } else if !size.is_number() {
        let message = "pledgedSrcSize must be a number";
        return throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_TYPE", message);
    } else {
        let size = size.as_number();
        let message = if size.fract() != 0.0 || size.abs() > 9007199254740991.0 {
            "pledgedSrcSize must be a safe integer"
        } else if size < 0.0 {
            "pledgedSrcSize must be non-negative"
        } else {
            ""
        };
        if !message.is_empty() {
            return throw_code(rt, ErrorKind::Range, "ERR_OUT_OF_RANGE", message);
        }
        Some(size as u64)
    };
    let dictionary = dictionary(rt, args.get(4))?;
    let params = numbers(rt, args.get(0))?;
    let codec: std::result::Result<Box<dyn Codec + Send>, _> = if COMPRESS {
        ZstdCompress::new(&params, pledged, &dictionary).map(|c| Box::new(c) as _)
    } else {
        let reject_garbage = args.get(5) == Value::TRUE;
        ZstdDecompress::new(&params, &dictionary, reject_garbage).map(|c| Box::new(c) as _)
    };
    match codec {
        Ok(codec) => stream.engine = Engine::Other(codec),
        Err(error) => return init_failed(rt, error.0),
    }
    Ok(Value::UNDEFINED)
}
fn init_failed(rt: &mut Runtime, message: &str) -> Result {
    throw_code(
        rt,
        ErrorKind::Error,
        "ERR_ZLIB_INITIALIZATION_FAILED",
        message,
    )
}

/// `write(flush, in, inOffset, inLength, out, outOffset, outLength)`
fn write<const ASYNC: bool>(rt: &mut Runtime, args: &Args) -> Result {
    let flush = rt.to_uint32(args.get(0))?;
    let from = args.get(1);
    let in_offset = rt.to_uint32(args.get(2))? as usize;
    let in_len = rt.to_uint32(args.get(3))? as usize;
    let to = args.get(4);
    let out_offset = rt.to_uint32(args.get(5))? as usize;
    let out_len = rt.to_uint32(args.get(6))? as usize;
    let (object, stream) = this(rt, args)?;
    if flush > 5 {
        return rt.throw_type("Invalid flush value");
    }
    match &stream.engine {
        Engine::None => return throw_plain(rt, "write before init"),
        Engine::Closed => return throw_plain(rt, "already finalized"),
        Engine::Away => return throw_plain(rt, "write already in progress"),
        _ => {}
    }
    // Nothing below runs JavaScript until the output is written.
    let input = if from.is_null() {
        Some(Default::default())
    } else {
        bytes::borrow(from)
    };
    let Some(input) = input else {
        return rt.throw_type("Bad argument");
    };
    let in_len = if from.is_null() { 0 } else { in_len };
    let in_offset = if from.is_null() { 0 } else { in_offset };
    let Some(in_range) = bytes::range(in_offset, in_len, input.len()) else {
        return throw_code(
            rt,
            ErrorKind::Range,
            "ERR_OUT_OF_RANGE",
            "input buffer is out of bounds",
        );
    };
    // Input and output may be parts of the same buffer: then work on a copy.
    let shared = crate::support::slice_of(to).is_some_and(|to| {
        let (a, b) = (input.as_ptr_range(), to.as_ptr_range());
        a.start < b.end && b.start < a.end
    });
    let input = if shared {
        input.into_owned().into()
    } else {
        input
    };
    let Some(output) = bytes::writable(to) else {
        return rt.throw_type("Bad argument");
    };
    let Some(out_range) = bytes::range(out_offset, out_len, output.len()) else {
        return throw_code(
            rt,
            ErrorKind::Range,
            "ERR_OUT_OF_RANGE",
            "output buffer is out of bounds",
        );
    };

    if !ASYNC {
        let output = &mut output[out_range];
        let input = &input[in_range];
        let codec = stream.engine.codec().expect("checked above");
        match codec.write(flush, input, output) {
            Ok(progress) => report(stream, progress),
            Err(error) => emit_error(rt, object, error),
        }
        return Ok(Value::UNDEFINED);
    }

    let (data, used) = match stream.rest.take() {
        Some(rest)
            if rest.from == from
                && rest.start + rest.used == in_offset
                && rest.data.len() - rest.used == in_len =>
        {
            (rest.data, rest.used)
        }
        _ => (Arc::new(input[in_range].to_vec()), 0),
    };
    let mut engine = std::mem::replace(&mut stream.engine, Engine::Away);
    let room = out_len.min(MAX_PIECE);
    let work = {
        let data = data.clone();
        move || {
            let mut output = vec![0; room];
            let codec = engine.codec().expect("checked above");
            let result = codec.write(flush, &data[used..], &mut output);
            if let Ok(progress) = &result {
                output.truncate(room - progress.avail_out);
            }
            (engine, output, result)
        }
    };
    // What the results need to find their way back: `to` is reachable from the
    // array that is kept alive.
    let held = rt.new_array_from(&[object.into(), to, from]);
    crate::pool::queue_work(
        rt,
        held.into(),
        work,
        move |rt, held, (engine, output, result)| {
            let held = held.as_object().expect("made above");
            let (object, to, from) = (held.elements()[0], held.elements()[1], held.elements()[2]);
            let object = object.as_object().expect("a stream");
            let stream = wrap::state_of::<Stream>(object).expect("a stream");
            stream.engine = engine;
            match result {
                Ok(mut progress) => {
                    // The program may have shrunk or detached the buffer.
                    if let Some(target) = bytes::writable(to)
                        && let Some(range) = bytes::range(out_offset, output.len(), target.len())
                    {
                        target[range].copy_from_slice(&output);
                    }
                    if progress.avail_out == 0 && progress.avail_in > 0 {
                        let used = data.len() - progress.avail_in;
                        // `in_offset` was that of the unused part.
                        let start = in_offset.saturating_sub(data.len() - in_len);
                        stream.rest = Some(Rest {
                            from,
                            data,
                            start,
                            used,
                        });
                    }
                    progress.avail_out += out_len - room;
                    report(stream, progress);
                    let callback = stream.callback;
                    let ids = wrap::data(object).expect("a stream").ids;
                    crate::async_hooks::call_back(rt, object, callback, &[], ids);
                }
                Err(error) => emit_error(rt, object, error),
            }
            let stream = wrap::state_of::<Stream>(object).expect("a stream");
            if stream.close_later {
                close_stream(stream);
            }
            Ok(())
        },
    );
    Ok(Value::UNDEFINED)
}

fn report(stream: &mut Stream, progress: Progress) {
    if let Some(result) = bytes::writable(stream.result)
        && let Some(result) = result.first_chunk_mut::<8>()
    {
        result[..4].copy_from_slice(&(progress.avail_out as u32).to_ne_bytes());
        result[4..].copy_from_slice(&(progress.avail_in as u32).to_ne_bytes());
    }
}

fn emit_error(rt: &mut Runtime, object: Object, error: CodecError) {
    let mut list = opon_vm::List::new(rt);
    let message = rt.string_value(&error.message);
    list.push(rt, message);
    list.push(rt, Value::int(error.errno));
    let code = rt.string_value(&error.code);
    list.push(rt, code);
    wrap::call(rt, object, "onerror", &list);
}

/// `params(level, strategy)`
fn params(rt: &mut Runtime, args: &Args) -> Result {
    let level = rt.to_int32(args.get(0))?;
    let strategy = rt.to_int32(args.get(1))?;
    let (object, stream) = this(rt, args)?;
    if !(-1..=9).contains(&level) || !(0..=4).contains(&strategy) {
        return throw_code(
            rt,
            ErrorKind::Range,
            "ERR_OUT_OF_RANGE",
            "invalid zlib parameters",
        );
    }
    let result = match &mut stream.engine {
        Engine::Zlib(zlib) => zlib.params(level, strategy),
        Engine::Away => {
            return throw_plain(rt, "Cannot set parameters while a write is in progress");
        }
        _ => Ok(()),
    };
    if let Err(error) = result {
        emit_error(rt, object, error);
    }
    Ok(Value::UNDEFINED)
}

fn reset(rt: &mut Runtime, args: &Args) -> Result {
    let (object, stream) = this(rt, args)?;
    if matches!(stream.engine, Engine::Away) {
        return throw_plain(rt, "Cannot reset zlib stream while a write is in progress");
    }
    stream.rest = None;
    if let Some(codec) = stream.engine.codec()
        && let Err(error) = codec.reset()
    {
        emit_error(rt, object, error);
    }
    Ok(Value::UNDEFINED)
}

fn close(rt: &mut Runtime, args: &Args) -> Result {
    let (_, stream) = this(rt, args)?;
    match stream.engine {
        Engine::Away => stream.close_later = true,
        _ => close_stream(stream),
    }
    Ok(Value::UNDEFINED)
}
fn close_stream(stream: &mut Stream) {
    stream.close_later = false;
    stream.engine = Engine::Closed;
    stream.rest = None;
}
