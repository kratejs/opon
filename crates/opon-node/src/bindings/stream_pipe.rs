//! `stream_pipe`: copies a stream, or a file, into another stream without
//! JavaScript in between. HTTP/2 sends files with it.

use super::fs::handle::range_of;
use crate::env::env;
use crate::pool::queue_work;
use crate::stream::{self, Listener, Stream, Written};
use crate::support::{Binding, object_arg, set};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::heap::Marker;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "stream_pipe",
    init,
};

#[derive(Clone, Copy)]
enum Source {
    Stream,
    /// Descriptor, where to read (-1: where it stands), and how much
    /// (-1: all).
    File {
        fd: i32,
        offset: i64,
        length: i64,
    },
}

struct Pipe {
    from: Source,
    source: Object,
    sink: Object,
    is_ended: bool,
    is_closed: bool,
    /// Another thread reads from the descriptor.
    is_reading: bool,
    pending: usize,
}
impl WrapState for Pipe {
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.source.into(), self.sink.into()]);
    }
}
fn state<'a>(pipe: Object) -> &'a mut Pipe {
    wrap::state_of::<Pipe>(pipe).expect("a pipe")
}

const CHUNK: usize = 64 << 10;

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    wrap::define_class(
        rt,
        target,
        "StreamPipe",
        Parent::Async,
        construct,
        &[
            ("start", |rt, args| {
                let pipe = this(rt, args)?;
                read_on(rt, pipe);
                Ok(Value::UNDEFINED)
            }),
            ("unpipe", |rt, args| {
                let pipe = this(rt, args)?;
                unpipe(rt, pipe);
                Ok(Value::UNDEFINED)
            }),
            ("isClosed", |rt, args| {
                Ok(state(this(rt, args)?).is_closed.into())
            }),
            ("pendingWrites", |rt, args| {
                Ok(state(this(rt, args)?).pending.into())
            }),
        ],
    );
    Ok(())
}
fn this(rt: &mut Runtime, args: &Args) -> Result<Object> {
    wrap::state::<Pipe>(rt, args.this)?;
    Ok(args.this.as_object().expect("it has a state"))
}

/// (source, sink)
fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let (source, sink) = (object_arg(rt, args, 0)?, object_arg(rt, args, 1)?);
    wrap::state::<Stream>(rt, sink.into())?;
    let from = match range_of(source) {
        Some((fd, offset, length)) => Source::File { fd, offset, length },
        None => {
            wrap::state::<Stream>(rt, source.into())?;
            Source::Stream
        }
    };
    let state = Pipe {
        from,
        source,
        sink,
        is_ended: false,
        is_closed: false,
        is_reading: false,
        pending: 0,
    };
    let pipe = wrap::construct_request(rt, args, "STREAMPIPE", state)?;
    let object = pipe.as_object().expect("just made");
    set(rt, object, "source", source.into());
    set(rt, object, "sink", sink.into());
    set(rt, source, "pipeTarget", pipe);
    set(rt, sink, "pipeSource", pipe);
    if let Source::Stream = from {
        let stream = wrap::state_of::<Stream>(source).expect("checked");
        stream.listener = Some(Listener {
            owner: object,
            read: |rt, pipe, _, data| received(rt, pipe, data),
            closed: |rt, pipe, _| unpipe(rt, pipe),
        });
    }
    Ok(pipe)
}

fn read_on(rt: &mut Runtime, pipe: Object) {
    let Pipe {
        from,
        source,
        is_closed,
        is_ended,
        ..
    } = *state(pipe);
    if is_closed || is_ended {
        return;
    }
    let Source::File { fd, offset, length } = from else {
        stream::read_start(rt, source);
        return;
    };
    let room = if length < 0 {
        CHUNK
    } else {
        CHUNK.min(length as usize)
    };
    if room == 0 {
        return received(rt, pipe, Err(uv::EOF));
    }
    state(pipe).is_reading = true;
    queue_work(
        rt,
        pipe.into(),
        move || {
            let mut bytes = vec![0u8; room];
            loop {
                // SAFETY: room for that many bytes.
                let n = unsafe {
                    let to = bytes.as_mut_ptr().cast();
                    if offset < 0 {
                        libc::read(fd, to, room)
                    } else {
                        libc::pread(fd, to, room, offset)
                    }
                };
                if n >= 0 {
                    bytes.truncate(n as usize);
                    return Ok(bytes);
                }
                match uv::last_error() {
                    error if error == -libc::EINTR => {}
                    error => return Err(error),
                }
            }
        },
        |rt, pipe, read| {
            let pipe = pipe.as_object().expect("a pipe");
            state(pipe).is_reading = false;
            if state(pipe).is_closed {
                tell_unpiped(rt, pipe);
                return Ok(());
            }
            match &read {
                Ok(bytes) if bytes.is_empty() => received(rt, pipe, Err(uv::EOF)),
                Ok(bytes) => {
                    if let Source::File { offset, length, .. } = &mut state(pipe).from {
                        let n = bytes.len() as i64;
                        *offset += if *offset >= 0 { n } else { 0 };
                        *length -= if *length >= 0 { n } else { 0 };
                    }
                    received(rt, pipe, Ok(bytes));
                }
                Err(error) => received(rt, pipe, Err(*error)),
            }
            // It does not go through `call_back`, so ticks are for us to run.
            crate::async_hooks::run_ticks(rt)
        },
    );
}

fn received(rt: &mut Runtime, pipe: Object, data: std::result::Result<&[u8], i32>) {
    let Pipe {
        from, source, sink, ..
    } = *state(pipe);
    let bytes = match data {
        Ok(bytes) => bytes,
        Err(error) => {
            state(pipe).is_ended = true;
            // The program hears of errors and the end as if there was no pipe.
            match from {
                Source::Stream => {
                    stream::read_stop(rt, source);
                    stream::emit_read(rt, source, error, Value::UNDEFINED);
                }
                Source::File { .. } => stream::emit_status(rt, source, error),
            }
            if state(pipe).pending == 0 {
                end(rt, pipe, sink);
            }
            return;
        }
    };
    state(pipe).pending += 1;
    match stream::write_native(rt, sink, &[bytes], pipe, written) {
        Written::Done => written(rt, pipe, 0),
        Written::Failed(error) => written(rt, pipe, error),
        Written::Later(_) => {
            // No more until that is gone, or a slow reader makes us hold it all.
            if let Source::Stream = from {
                stream::read_stop(rt, source);
            }
        }
    }
}

fn written(rt: &mut Runtime, pipe: Object, status: i32) {
    let pipe_state = state(pipe);
    pipe_state.pending -= 1;
    if pipe_state.is_closed {
        return;
    }
    if status < 0 {
        return unpipe(rt, pipe);
    }
    if pipe_state.is_ended {
        if pipe_state.pending == 0 {
            let sink = pipe_state.sink;
            end(rt, pipe, sink);
        }
        return;
    }
    read_on(rt, pipe);
}

fn end(rt: &mut Runtime, pipe: Object, sink: Object) {
    if state(pipe).is_closed {
        return;
    }
    stream::shutdown_native(rt, sink, pipe, |_, _, _| {});
    unpipe(rt, pipe);
}

fn unpipe(rt: &mut Runtime, pipe: Object) {
    let Pipe {
        from,
        source,
        is_closed,
        ..
    } = *state(pipe);
    if is_closed {
        return;
    }
    state(pipe).is_closed = true;
    if let Source::Stream = from
        && let Some(stream) = wrap::state_of::<Stream>(source)
        && stream.listener.take_if(|l| l.owner == pipe).is_some()
        && stream.is_reading
    {
        stream::read_stop(rt, source);
    }
    // The program closes the descriptor then, which another thread must not be
    // reading from: its number may be somebody else's a moment later.
    if !state(pipe).is_reading {
        tell_unpiped(rt, pipe);
    }
}
/// Calls `onunpipe`, later, as this may happen in the middle of a write.
fn tell_unpiped(rt: &mut Runtime, pipe: Object) {
    env(rt).event_loop.add_closing(pipe.into(), |rt, pipe| {
        let pipe = pipe.as_object().expect("a pipe");
        wrap::call(rt, pipe, "onunpipe", &[]);
        let Pipe { source, sink, .. } = *state(pipe);
        set(rt, source, "pipeTarget", Value::NULL);
        set(rt, sink, "pipeSource", Value::NULL);
        set(rt, pipe, "source", Value::NULL);
        set(rt, pipe, "sink", Value::NULL);
    });
}
