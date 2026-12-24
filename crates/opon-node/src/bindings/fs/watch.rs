//! `fs.watch` through inotify, and `fs.watchFile`, which looks again and
//! again.

use super::request::{STAT_FIELDS, Stat, StatArrays, stat, write_fields};
use super::{cstring, encoding_arg};
use crate::encoding::{self, Encoding};
use crate::env::env;
use crate::event_loop::READABLE;
use crate::support::{Binding, bool_arg, bytes_arg, number_arg};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::function::NativeFn;
use opon_vm::{Args, Object, Result, Runtime, Value};

// ---------------------------------------------------------------------------
// fs.watch

struct Event {
    /// An inotify instance of its own, or -1.
    fd: i32,
    encoding: Encoding,
    /// What events of the watched file itself are called.
    name: Vec<u8>,
}
impl WrapState for Event {
    fn close(&mut self, rt: &mut Runtime, _: Object) {
        if self.fd >= 0 {
            env(rt).event_loop.unwatch(self.fd);
            // SAFETY: the descriptor is this object's.
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
    }
}

pub static EVENT_BINDING: Binding = Binding {
    name: "fs_event_wrap",
    init: |rt, target| {
        let construct: NativeFn = |rt, args| {
            let state = Event {
                fd: -1,
                encoding: Encoding::Utf8,
                name: Vec::new(),
            };
            wrap::construct_handle(rt, args, "FSEVENTWRAP", state)
        };
        let class = wrap::define_class(
            rt,
            target,
            "FSEvent",
            Parent::Handle,
            construct,
            &[("start", start)],
        );
        let proto = crate::support::prototype_of(rt, class);
        let key = rt.key("initialized");
        let initialized: NativeFn = |_, args| {
            let event = args.this.as_object().and_then(wrap::state_of::<Event>);
            Ok(event.is_some_and(|e| e.fd >= 0).into())
        };
        rt.define_accessor(proto, key, Some(initialized), None, 0);
        Ok(())
    },
};

/// (path, persistent, recursive, encoding)
fn start(rt: &mut Runtime, args: &Args) -> Result {
    let event = wrap::state::<Event>(rt, args.this)?;
    let object = args.this.as_object().expect("it has state");
    if event.fd >= 0 {
        return Ok(Value::int(0));
    }
    let path = bytes_arg(rt, args.get(0))?;
    let Ok(name) = cstring(&path, "watch") else {
        return Ok(uv::EINVAL.into());
    };
    const EVENTS: u32 = libc::IN_ATTRIB
        | libc::IN_CREATE
        | libc::IN_MODIFY
        | libc::IN_DELETE
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO;
    // SAFETY: a valid string; the descriptor is this object's.
    let fd = unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return Ok(uv::last_error().into());
        }
        if libc::inotify_add_watch(fd, name.as_ptr(), EVENTS) < 0 {
            let error = uv::last_error();
            libc::close(fd);
            return Ok(error.into());
        }
        fd
    };
    let base = path
        .iter()
        .rposition(|b| *b == b'/')
        .map_or(&path[..], |i| &path[i + 1..]);
    *event = Event {
        fd,
        encoding: encoding_arg(args, 3),
        name: base.to_vec(),
    };
    if let Err(error) = env(rt)
        .event_loop
        .watch(fd, READABLE, ready, object.into(), false)
    {
        return Ok(uv::from_io(&error).into());
    }
    if !bool_arg(args, 1) {
        wrap::unreference(rt, object);
    }
    wrap::set_active(rt, object, true);
    Ok(Value::int(0))
}

fn ready(rt: &mut Runtime, object: Value, _: u32) {
    let object = object.as_object().expect("a handle");
    // Aligned as the events in it.
    let mut buffer = [0u64; 512];
    loop {
        let Some(event) = wrap::state_of::<Event>(object).filter(|e| e.fd >= 0) else {
            return;
        };
        // SAFETY: room for the bytes asked for.
        let n = unsafe { libc::read(event.fd, buffer.as_mut_ptr().cast(), size_of_val(&buffer)) };
        if n <= 0 {
            return;
        }
        // SAFETY: the system filled that much.
        let mut bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), n as usize) };
        const HEAD: usize = size_of::<libc::inotify_event>();
        while bytes.len() >= HEAD {
            // SAFETY: there is a whole head.
            let head = unsafe {
                bytes
                    .as_ptr()
                    .cast::<libc::inotify_event>()
                    .read_unaligned()
            };
            let (name, rest) = bytes[HEAD..].split_at(head.len as usize);
            bytes = rest;
            if head.mask & libc::IN_IGNORED != 0 {
                continue;
            }
            let name = name.split(|b| *b == 0).next().unwrap_or(&[]);
            let (name, encoding) = (
                if name.is_empty() { &event.name } else { name },
                event.encoding,
            );
            let is_change = head.mask & !(libc::IN_ATTRIB | libc::IN_MODIFY | libc::IN_ISDIR) == 0;
            let kind = rt.string_value(if is_change { "change" } else { "rename" });
            let name = match encoding::decode(rt, name, encoding) {
                Ok(name) => name,
                Err(_) => {
                    rt.take_exception();
                    Value::NULL
                }
            };
            wrap::call(rt, object, "onchange", &[Value::int(0), kind, name]);
            // The callback may have closed it.
            if wrap::state_of::<Event>(object).is_none_or(|e| e.fd < 0) {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// fs.watchFile

struct Watcher {
    path: Vec<u8>,
    interval: u64,
    bigint: bool,
    timer: Option<(u64, u32)>,
    /// The last look: an error, or what there was.
    last: Option<std::result::Result<Stat, i32>>,
}
impl WrapState for Watcher {
    fn close(&mut self, rt: &mut Runtime, _: Object) {
        if let Some(timer) = self.timer.take() {
            env(rt).event_loop.cancel_timer(timer);
        }
        self.interval = 0;
    }
}

pub fn define_stat_watcher(rt: &mut Runtime, target: Object) {
    let construct: NativeFn = |rt, args| {
        let state = Watcher {
            path: Vec::new(),
            interval: 0,
            bigint: bool_arg(args, 0),
            timer: None,
            last: None,
        };
        wrap::construct_handle(rt, args, "STATWATCHER", state)
    };
    // (path, interval)
    let start: NativeFn = |rt, args| {
        let watcher = wrap::state::<Watcher>(rt, args.this)?;
        let object = args.this.as_object().expect("it has state");
        watcher.path = bytes_arg(rt, args.get(0))?;
        watcher.interval = (number_arg(args, 1) as u64).max(1);
        wrap::set_active(rt, object, true);
        look(rt, object.into());
        Ok(Value::int(0))
    };
    wrap::define_class(
        rt,
        target,
        "StatWatcher",
        Parent::Handle,
        construct,
        &[("start", start)],
    );
}

fn look(rt: &mut Runtime, object: Value) {
    let handle = object.as_object().expect("a handle");
    let watcher = wrap::state_of::<Watcher>(handle).expect("a watcher");
    watcher.timer = None;
    let path = watcher.path.clone();
    let work = move || {
        let name = cstring(&path, "stat").map_err(|f| f.errno)?;
        stat(libc::AT_FDCWD, Some(&name), true)
    };
    // Whether the loop waits is up to the handle, not to this look.
    let completer = rt.begin_operation(object, false);
    crate::pool::submit(Box::new(move || {
        let found = work();
        completer.complete(move |rt, object| {
            compare(rt, object.as_object().expect("a handle"), found);
            Ok(())
        });
    }));
}

fn compare(rt: &mut Runtime, object: Object, now: std::result::Result<Stat, i32>) {
    let watcher = wrap::state_of::<Watcher>(object).expect("a watcher");
    if watcher.interval == 0 || !wrap::is_open(object) {
        return;
    }
    let before = watcher.last.replace(now);
    let differs = match (&before, &now) {
        // The first look only tells if there is nothing.
        (None, now) => now.is_err(),
        (Some(Err(a)), Err(b)) => a != b,
        // Reading a file changes nothing.
        (Some(Ok(a)), Ok(b)) => (0..STAT_FIELDS).any(|i| !(10..12).contains(&i) && a[i] != b[i]),
        _ => true,
    };
    if differs {
        let nothing = [0; STAT_FIELDS];
        let old = before.and_then(|b| b.ok()).unwrap_or(nothing);
        let (status, new) = match now {
            Ok(new) => (0, new),
            Err(errno) => (errno, nothing),
        };
        let arrays = rt.extension::<StatArrays>().expect("made with the binding");
        write_fields(&arrays.numbers, &arrays.bigints, &new, 0, watcher.bigint);
        let array = write_fields(
            &arrays.numbers,
            &arrays.bigints,
            &old,
            STAT_FIELDS,
            watcher.bigint,
        );
        // `onchange` compares with -1.
        let status = if status < 0 { -1 } else { status };
        wrap::call(rt, object, "onchange", &[status.into(), array]);
    }
    let watcher = wrap::state_of::<Watcher>(object).expect("a watcher");
    if watcher.interval > 0 && wrap::is_open(object) {
        watcher.timer = Some(
            env(rt)
                .event_loop
                .add_timer(watcher.interval, object.into(), look),
        );
    }
}
