//! `os.Worker`: another runtime on a thread of its own.
//!
//! Each direction has a [`Queue`]. Messages stay in it until the receiving end
//! has a handler; then every message sends a note to the receiving runtime,
//! which takes one message for each.

use crate::host::{class, host, prototype};
use crate::{globals, module_loader, report};
use opon_vm::cell::{Kind, flag};
use opon_vm::function::is_callable;
use opon_vm::heap::Marker;
use opon_vm::host_events::HostSender;
use opon_vm::object::{NativeData, Object};
use opon_vm::serialize::{ReadOptions, Refused, WriteOptions, Written};
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct QueueState {
    messages: VecDeque<Written>,
    /// Who is waiting: a runtime and the number of its port.
    receiver: Option<(HostSender, u64)>,
    /// The sending side is gone.
    closed: bool,
}
#[derive(Default)]
pub struct Queue(Mutex<QueueState>);

impl Queue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn send(&self, message: Written) {
        let mut state = self.lock();
        state.messages.push_back(message);
        if let Some((sender, port)) = &state.receiver {
            notify(sender, *port);
        }
    }
    fn set_receiver(&self, receiver: Option<(HostSender, u64)>) {
        let mut state = self.lock();
        if let Some((sender, port)) = &receiver {
            state.messages.iter().for_each(|_| notify(sender, *port));
        }
        state.receiver = receiver;
    }
    /// Nothing more will be sent.
    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        if let Some((sender, port)) = &state.receiver {
            // Wakes the loop, which then sees that there is nothing left.
            notify(sender, *port);
        }
    }
}

fn notify(sender: &HostSender, port: u64) {
    sender.send(move |rt| receive(rt, port));
}

/// The two directions, as one side sees them.
#[derive(Clone)]
pub struct Link {
    incoming: Arc<Queue>,
    outgoing: Arc<Queue>,
}

/// What a `Worker` object stands for. Lives in the host's state: its handler
/// must work even if nothing refers to the object.
pub struct Port {
    link: Link,
    /// A function or null.
    handler: Value,
}
impl Port {
    pub fn trace(&self, marker: &mut Marker) {
        marker.value(self.handler);
    }
    pub fn keeps_alive(&self) -> bool {
        if self.handler.is_null() {
            return false;
        }
        let state = self.link.incoming.lock();
        !state.closed || !state.messages.is_empty()
    }
}

struct WorkerData {
    port: u64,
}
impl NativeData for WorkerData {
    const KIND: Kind = Kind::Native;
}

fn new_port(rt: &mut Runtime, link: Link, proto: Object) -> Object {
    let mut host = host(rt);
    let port = host.next_port;
    host.next_port += 1;
    host.ports.insert(
        port,
        Port {
            link,
            handler: Value::NULL,
        },
    );
    rt.new_native(Some(proto), WorkerData { port })
}

/// The class, for `os.Worker`.
pub fn constructor(rt: &mut Runtime) -> Result {
    let proto = prototype::<class::Worker>(rt, init);
    let key = rt.names.constructor;
    rt.get(proto, key)
}

fn init(rt: &mut Runtime, proto: Object) {
    let ctor = rt.new_constructor("Worker", 1, construct, proto);
    ctor.set_flag(flag::CONSTRUCTOR);
    rt.define_methods(proto, &[("postMessage", 1, post_message)]);
    let key = rt.key("onmessage");
    rt.define_accessor(proto, key, Some(get_handler), Some(set_handler), 0);
    rt.define_tag(proto, "Worker");
    if let Some(link) = host(rt).parent.clone() {
        let parent = new_port(rt, link, proto);
        rt.define_builtin(ctor, "parent", parent.into(), attr::ALL);
    }
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "Worker")?;
    if host(rt).parent.is_some() {
        return rt.throw_type("cannot create a worker inside a worker");
    }
    let Some(referrer) = rt.caller_name() else {
        return rt.throw_type("could not determine calling script or module name");
    };
    let specifier = rt.to_string(args.get(0))?.to_rust_string();
    let options = host(rt).options.clone();
    let there = Link {
        incoming: Arc::default(),
        outgoing: Arc::default(),
    };
    let here = Link {
        incoming: there.outgoing.clone(),
        outgoing: there.incoming.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("worker".into())
        .stack_size(8 << 20)
        .spawn(move || run(options, there, &specifier, &referrer));
    if let Err(error) = spawned {
        return rt.throw_type(&format!("could not create worker: {error}"));
    }
    let default = prototype::<class::Worker>(rt, init);
    let key = rt.names.prototype;
    let proto = match args.new_target.as_object() {
        Some(target) => rt.get(target, key)?.as_object().unwrap_or(default),
        None => default,
    };
    Ok(new_port(rt, here, proto).into())
}

/// The body of a worker's thread.
fn run(options: globals::Options, link: Link, specifier: &str, referrer: &str) {
    /// Even if the thread panics, the other side must not wait for ever.
    struct Close(Arc<Queue>);
    impl Drop for Close {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let _close = Close(link.outgoing.clone());
    let mut rt = (options.new_runtime)();
    rt.new_realm();
    globals::install(&mut rt, &options);
    host(&rt).parent = Some(link);
    rt.enter(|rt| {
        module_loader::set_main(rt, None);
        let result = rt.import_module(specifier, Some(referrer));
        let result = result.and_then(|promise| crate::event_loop::wait_for(rt, promise));
        if result.is_err() {
            report::report_exception(rt);
        }
        // An exception in a handler does not end the worker.
        while crate::event_loop::run_event_loop(rt).is_err() {
            report::report_exception(rt);
        }
    });
}

/// Takes one message out of a port's queue and hands it to its function.
fn receive(rt: &mut Runtime, port: u64) -> Result<()> {
    let host = host(rt);
    let Some(state) = host.ports.get(&port) else {
        return Ok(());
    };
    let handler = state.handler;
    if handler.is_null() {
        return Ok(());
    }
    let message = state.link.incoming.lock().messages.pop_front();
    let Some(message) = message else {
        return Ok(());
    };
    let data = rt.read_value(
        &message.bytes,
        &message.shared,
        ReadOptions { references: true },
    );
    let result = data.and_then(|data| {
        let event = rt.new_object();
        rt.define_builtin(event, "data", data, attr::ALL);
        rt.call(handler, Value::UNDEFINED, &[event.into()])
    });
    if result.is_err() && host.parent.is_some() {
        report::report_exception(rt);
        return Ok(());
    }
    result.map(drop)
}

fn this_port<'a>(rt: &mut Runtime, args: &Args) -> Result<(u64, &'a mut Port)> {
    let Some(data) = args.this.as_object().and_then(|o| o.data::<WorkerData>()) else {
        return rt.throw_type("Worker object expected");
    };
    let mut host = host(rt).data();
    // SAFETY: ports are never removed, and the callers use this one before
    // anything else can.
    let port = host
        .ports
        .get_mut(&data.port)
        .map(|p| unsafe { &mut *(p as *mut Port) });
    Ok((data.port, port.expect("ports are never removed")))
}

fn post_message(rt: &mut Runtime, args: &Args) -> Result {
    let (_, port) = this_port(rt, args)?;
    let queue = port.link.outgoing.clone();
    let options = WriteOptions {
        references: true,
        shared: true,
        trusted: true,
        ..WriteOptions::default()
    };
    match rt.write_value(args.get(0), options) {
        Ok(message) => queue.send(message),
        Err(Refused::Thrown(throw)) => return Err(throw),
        Err(Refused::Uncloneable(what)) => return rt.throw_type(&format!("cannot send {what}")),
    }
    Ok(Value::UNDEFINED)
}

fn get_handler(rt: &mut Runtime, args: &Args) -> Result {
    Ok(this_port(rt, args)?.1.handler)
}

fn set_handler(rt: &mut Runtime, args: &Args) -> Result {
    let function = args.get(0);
    let (number, port) = this_port(rt, args)?;
    if !function.is_null() && !is_callable(function) {
        return rt.throw_type("not a function");
    }
    let had_handler = !port.handler.is_null();
    port.handler = function;
    if function.is_null() {
        port.link.incoming.set_receiver(None);
    } else if !had_handler {
        port.link
            .incoming
            .set_receiver(Some((rt.host_sender(), number)));
    }
    Ok(Value::UNDEFINED)
}
