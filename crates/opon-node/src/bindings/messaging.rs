//! `messaging`: `structuredClone`, message ports and broadcast channels.
//!
//! A message is bytes of the engine's serializer and a list of *parts*: things
//! that are moved instead of copied, or that know themselves how to be made
//! again. Any thread may read it. A binding whose objects can be cloned adds a
//! function to [`CLONERS`].

use crate::async_hooks::call_back;
use crate::bootstrap::PerContext;
use crate::env::env;
use crate::support::{Binding, methods, object_arg, set, string_arg, symbol_key, throw_code};
use crate::wrap::{self, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::host_events::HostSender;
use opon_vm::object::NativeData;
use opon_vm::realm::Intrinsic;
use opon_vm::serialize::{HostObjects, ReadOptions, Refused, WriteOptions, Written};
use opon_vm::shape::attr;
use opon_vm::typed_array::{BufferData, Bytes, Storage};
use opon_vm::{Args, List, Object, Result, Runtime, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// Something in a message that is no plain data.
pub trait Part: Send {
    /// Makes the object on the receiving side.
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object>;
    /// Another one, if it can go to several receivers.
    fn copy(&self) -> Option<Box<dyn Part>> {
        None
    }
}

/// Bindings whose objects can be cloned: each makes a part of an object of its
/// own class.
static CLONERS: &[fn(Object) -> Option<Box<dyn Part>>] = &[
    super::blob::to_part,
    super::block_list::to_part,
    #[cfg(feature = "crypto")]
    super::crypto::keys::to_part,
    #[cfg(feature = "crypto")]
    super::crypto::x509::to_part,
];

pub struct Message {
    written: Written,
    parts: Vec<Option<Box<dyn Part>>>,
    /// Which parts are ports, for `event.ports`.
    ports: Vec<usize>,
}

const CANNOT_CLONE: &str = "Cannot clone object of unsupported type.";
const CANNOT_TRANSFER: &str = "Cannot transfer object of unsupported type.";

// ---------------------------------------------------------------------------
// DOMException

/// `new DOMException(message, name)` of the current context's class.
pub fn dom_exception(rt: &mut Runtime, message: &str, name: &str) -> Value {
    let made = (|| {
        let class = dom_exception_class(rt)?;
        let args = [message, name].map(|text| rt.string_value(text));
        rt.construct(class, &args, class)
    })();
    match rt.catch(made) {
        Ok(Ok(error)) => error,
        _ => rt.new_error(ErrorKind::Error, message).into(),
    }
}
fn dom_exception_class(rt: &mut Runtime) -> Result {
    let exports = rt.extension::<PerContext>().expect("made at the start").0;
    rt.get_str(exports, "DOMException")
}
#[cold]
fn throw_data_clone<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    let error = dom_exception(rt, message, "DataCloneError");
    rt.throw(error)
}

// ---------------------------------------------------------------------------
// Writing

fn refused<T>(rt: &mut Runtime, message: &str) -> std::result::Result<T, Refused> {
    let Err(throw) = throw_data_clone::<()>(rt, message) else {
        unreachable!()
    };
    Err(throw.into())
}

struct Writer {
    transfer: List,
    /// First one for each entry of `transfer`, filled in at the end.
    parts: Vec<Option<Box<dyn Part>>>,
}
impl HostObjects for Writer {
    fn write(&mut self, rt: &mut Runtime, o: Object) -> std::result::Result<Option<u32>, Refused> {
        if let Some(i) = self.transfer.iter().position(|v| *v == o.into()) {
            return Ok(Some(i as u32));
        }
        let part: Box<dyn Part> = match transfer_mode(rt, o) {
            Some(mode) if mode & CLONEABLE != 0 => {
                Box::new(ScriptPart::new(rt, o, "messaging_clone_symbol")?)
            }
            Some(0) => return refused(rt, CANNOT_CLONE),
            Some(_) => return refused(rt, NOT_LISTED),
            None if o.kind() == Kind::Native => match CLONERS.iter().find_map(|f| f(o)) {
                Some(part) => part,
                None if wrap::state_of::<Port>(o).is_some() => return refused(rt, NOT_LISTED),
                None => return refused(rt, CANNOT_CLONE),
            },
            None => return Ok(None),
        };
        self.parts.push(Some(part));
        Ok(Some(self.parts.len() as u32 - 1))
    }
    fn read(&mut self, rt: &mut Runtime, _: u32) -> Result<Object> {
        rt.throw_type("this message is being written")
    }
}
const NOT_LISTED: &str =
    "Object that needs transfer was found in message but not listed in transferList";

const TRANSFERABLE: i32 = 1;
const CLONEABLE: i32 = 2;
/// What an object of the library allows; nothing for all others.
fn transfer_mode(rt: &mut Runtime, o: Object) -> Option<i32> {
    let key = symbol_key(env(rt).private("transfer_mode_private_symbol"));
    Some(rt.ordinary_property(o, key)?.value.as_number() as i32)
}

/// An object of a class of the library: its data, and which class it is.
struct ScriptPart {
    info: String,
    data: Message,
}
impl ScriptPart {
    /// Asks the object for its data, through the method under `symbol`.
    fn new(
        rt: &mut Runtime,
        o: Object,
        symbol: &str,
    ) -> std::result::Result<ScriptPart, opon_vm::Throw> {
        let env = env(rt);
        let method = rt.get(o, symbol_key(env.symbol(symbol)))?;
        if !is_callable(method) {
            throw_data_clone::<()>(rt, CANNOT_CLONE)?;
        }
        let mut nested = List::new(rt);
        if symbol == "messaging_transfer_symbol" {
            let list = rt.get(o, symbol_key(env.symbol("messaging_transfer_list_symbol")))?;
            if is_callable(list) {
                let list = rt.call(list, o.into(), &[])?;
                nested = rt.iterate_to_list(list)?;
            }
        }
        let answer = rt.call(method, o.into(), &[])?;
        let Some(answer) = answer.as_object() else {
            return throw_data_clone(rt, CANNOT_CLONE);
        };
        let info = rt.get_str(answer, "deserializeInfo")?;
        let info = rt.to_string(info)?.to_rust_string();
        let data = rt.get_str(answer, "data")?;
        Ok(ScriptPart {
            info,
            data: Message::new(rt, data, nested, None)?,
        })
    }
}
impl Part for ScriptPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let env = env(rt);
        let info = rt.string_value(&self.info);
        let made = rt.call(env.callbacks.deserialize_object, Value::UNDEFINED, &[info])?;
        let Some(object) = made.as_object() else {
            return throw_data_clone(rt, CANNOT_CLONE);
        };
        let (data, _) = self.data.read(rt)?;
        let key = symbol_key(env.symbol("messaging_deserialize_symbol"));
        rt.invoke(object.into(), key, &[data])?;
        Ok(object)
    }
    fn copy(&self) -> Option<Box<dyn Part>> {
        Some(Box::new(ScriptPart {
            info: self.info.clone(),
            data: self.data.copy()?,
        }))
    }
}

/// The memory of an `ArrayBuffer`.
struct BufferPart {
    storage: Storage,
    max_len: Option<usize>,
}
impl Part for BufferPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        let proto = rt.intrinsic(Intrinsic::ArrayBufferPrototype);
        let data = BufferData::new(Bytes::Owned(self.storage), self.max_len, false);
        Ok(rt.new_buffer_object(Some(proto), data))
    }
}
fn take_buffer(rt: &mut Runtime, o: Object) -> Result<Box<dyn Part>> {
    let mut buffer = o.data::<BufferData>().expect("checked before");
    let (length, max_len) = (buffer.len(), buffer.max_len());
    let storage = match buffer.detach() {
        Bytes::Owned(storage) => storage,
        Bytes::External { ptr, len, .. } => {
            let storage = rt.new_storage(len, len)?;
            // SAFETY: the owner is alive until the end of this arm.
            unsafe { storage.ptr().copy_from_nonoverlapping(ptr, len) };
            storage
        }
        Bytes::Detached => return throw_data_clone(rt, CANNOT_TRANSFER),
    };
    rt.forget_external(length);
    Ok(Box::new(BufferPart { storage, max_len }))
}

impl Message {
    /// Writes `value`. What is in `transfer` moves into the message, if all
    /// goes well. `source` is the port that sends it.
    pub fn new(
        rt: &mut Runtime,
        value: Value,
        transfer: List,
        source: Option<Object>,
    ) -> Result<Message> {
        let untransferable = symbol_key(env(rt).private("untransferable_object_private_symbol"));
        for (i, item) in transfer.iter().enumerate() {
            let is_repeated = transfer[..i].contains(item);
            let Some(o) = item.as_object() else {
                return throw_data_clone(rt, "Found invalid value in transferList.");
            };
            if let Some(buffer) = o.data::<BufferData>() {
                if buffer.is_detached()
                    || buffer.is_immutable()
                    || rt.ordinary_property(o, untransferable).is_some()
                {
                    return throw_data_clone(rt, CANNOT_TRANSFER);
                }
                if is_repeated {
                    return throw_data_clone(rt, "Transfer list contains duplicate ArrayBuffer");
                }
                continue;
            }
            if rt.ordinary_property(o, untransferable).is_some() {
                return throw_data_clone(rt, CANNOT_TRANSFER);
            }
            if is_repeated {
                return throw_data_clone(rt, "Transfer list contains duplicate host object");
            }
            if wrap::state_of::<Port>(o).is_some() {
                if Some(o) == source {
                    return throw_data_clone(rt, "Transfer list contains source port");
                }
                if !wrap::is_open(o) {
                    return throw_data_clone(
                        rt,
                        "MessagePort in transfer list is already detached",
                    );
                }
                continue;
            }
            match transfer_mode(rt, o) {
                Some(mode) if mode & TRANSFERABLE != 0 => {}
                Some(_) => return throw_data_clone(rt, CANNOT_TRANSFER),
                None => return throw_data_clone(rt, "Found invalid value in transferList."),
            }
        }
        let mut writer = Writer {
            transfer,
            parts: (0..transfer.len()).map(|_| None).collect(),
        };
        let options = WriteOptions {
            references: true,
            shared: true,
            clone: true,
            trusted: true,
        };
        let written = match rt.write_value_with(value, options, Some(&mut writer)) {
            Ok(written) => written,
            Err(Refused::Thrown(throw)) => return Err(throw),
            Err(Refused::Uncloneable(what)) => {
                return throw_data_clone(rt, &format!("{what} could not be cloned."));
            }
        };
        let mut message = Message {
            written,
            parts: writer.parts,
            ports: Vec::new(),
        };
        for (i, item) in transfer.iter().enumerate() {
            let o = item.as_object().expect("checked above");
            let part: Box<dyn Part> = if o.data::<BufferData>().is_some() {
                // A getter may have detached it meanwhile.
                take_buffer(rt, o)?
            } else if wrap::state_of::<Port>(o).is_some() {
                message.ports.push(i);
                Box::new(PortPart(detach_port(rt, o)?))
            } else {
                Box::new(ScriptPart::new(rt, o, "messaging_transfer_symbol")?)
            };
            message.parts[i] = Some(part);
        }
        Ok(message)
    }

    /// Makes the value, and the ports that came with it.
    pub fn read(self, rt: &mut Runtime) -> Result<(Value, List)> {
        let mut reader = Reader {
            parts: self.parts,
            made: List::new(rt),
        };
        for _ in 0..reader.parts.len() {
            reader.made.push(rt, Value::EMPTY);
        }
        let options = ReadOptions { references: true };
        let value = rt.read_value_with(
            &self.written.bytes,
            &self.written.shared,
            options,
            Some(&mut reader),
        )?;
        let mut ports = List::new(rt);
        for i in self.ports {
            let port = reader.read(rt, i as u32)?;
            ports.push(rt, port.into());
        }
        Ok((value, ports))
    }

    fn copy(&self) -> Option<Message> {
        let parts = self
            .parts
            .iter()
            .map(|p| p.as_ref()?.copy().map(Some))
            .collect::<Option<_>>()?;
        Some(Message {
            written: self.written.clone(),
            parts,
            ports: Vec::new(),
        })
    }
}

struct Reader {
    parts: Vec<Option<Box<dyn Part>>>,
    made: List,
}
impl HostObjects for Reader {
    fn write(&mut self, _: &mut Runtime, _: Object) -> std::result::Result<Option<u32>, Refused> {
        Ok(None)
    }
    fn read(&mut self, rt: &mut Runtime, n: u32) -> Result<Object> {
        let n = n as usize;
        if let Some(object) = self.made.get(n).and_then(|v| v.as_object()) {
            return Ok(object);
        }
        let Some(part) = self.parts.get_mut(n).and_then(Option::take) else {
            return rt.throw_type("invalid message");
        };
        let object = part.receive(rt)?;
        self.made[n] = object.into();
        Ok(object)
    }
}

/// (value, { transfer })
fn structured_clone(rt: &mut Runtime, args: &Args) -> Result {
    let transfer = match args.get(1).as_object() {
        Some(options) => rt.get_str(options, "transfer")?,
        None => Value::UNDEFINED,
    };
    let transfer = if transfer.is_nullish() {
        List::new(rt)
    } else {
        rt.iterate_to_list(transfer)?
    };
    let value = args.get(0);
    if transfer.is_empty() && !value.is_object() && !value.is_symbol() {
        return Ok(value);
    }
    Ok(Message::new(rt, value, transfer, None)?.read(rt)?.0)
}

// ---------------------------------------------------------------------------
// Ports
//
// A *group* is all ends that hear each other: the two of a channel, or any
// number with the name of a broadcast channel. An end has a queue, and an
// owner while some object stands for it.

enum Entry {
    Message(Message),
    /// The other end is gone.
    Close,
}
#[derive(Default)]
struct EndState {
    queue: VecDeque<Entry>,
    /// Who to wake, and the number of the port there.
    owner: Option<(HostSender, u64)>,
    is_closed: bool,
}
pub struct End {
    group: Arc<Group>,
    state: Mutex<EndState>,
}
struct Group {
    ends: Mutex<Vec<Weak<End>>>,
    is_broadcast: bool,
}

/// Locks something whose data is whole whenever it is unlocked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl End {
    fn new(group: &Arc<Group>) -> Arc<End> {
        let end = Arc::new(End {
            group: group.clone(),
            state: Mutex::default(),
        });
        lock(&group.ends).push(Arc::downgrade(&end));
        end
    }
    fn others(&self) -> Vec<Arc<End>> {
        let ends = lock(&self.group.ends);
        ends.iter()
            .filter_map(Weak::upgrade)
            .filter(|end| !std::ptr::eq(&**end, self))
            .collect()
    }
    fn put(&self, entry: Entry) {
        let mut state = lock(&self.state);
        if state.is_closed {
            return;
        }
        state.queue.push_back(entry);
        let owner = state.owner.clone();
        drop(state);
        if let Some((sender, id)) = owner {
            sender.send(move |rt| {
                arrived(rt, id);
                Ok(())
            });
        }
    }
    /// Nobody will read it any more.
    fn close(&self) {
        let mut state = lock(&self.state);
        if std::mem::replace(&mut state.is_closed, true) {
            return;
        }
        state.queue.clear();
        state.owner = None;
        drop(state);
        lock(&self.group.ends).retain(|end| !std::ptr::eq(end.as_ptr(), self));
        if !self.group.is_broadcast {
            self.others().iter().for_each(|end| end.put(Entry::Close));
        }
    }
}
impl Drop for End {
    fn drop(&mut self) {
        self.close();
    }
}

/// A new channel, for this module and for threads.
pub fn new_channel() -> (Arc<End>, Arc<End>) {
    let group = Arc::new(Group {
        ends: Mutex::default(),
        is_broadcast: false,
    });
    (End::new(&group), End::new(&group))
}

fn broadcast_end(name: &str) -> Arc<End> {
    static NAMED: Mutex<Option<HashMap<String, Weak<Group>>>> = Mutex::new(None);
    let mut named = lock(&NAMED);
    let named = named.get_or_insert_default();
    named.retain(|_, group| group.strong_count() > 0);
    let group = named.get(name).and_then(Weak::upgrade).unwrap_or_else(|| {
        let group = Arc::new(Group {
            ends: Mutex::default(),
            is_broadcast: true,
        });
        named.insert(name.to_string(), Arc::downgrade(&group));
        group
    });
    End::new(&group)
}

/// The state of a `MessagePort`.
struct Port {
    id: u64,
    /// `None` once it was transferred or closed.
    end: Option<Arc<End>>,
    /// Between `start` and `stop`.
    is_receiving: bool,
}
impl WrapState for Port {
    fn close(&mut self, _: &mut Runtime, _: Object) {
        if let Some(end) = self.end.take() {
            end.close();
        }
    }
}

struct Class {
    port: Object,
}
impl NativeData for Class {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.port.into());
    }
}

struct PortPart(Arc<End>);
impl Part for PortPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        new_port(rt, self.0)
    }
}

/// An object for an end that has none.
pub fn new_port(rt: &mut Runtime, end: Arc<End>) -> Result<Object> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let class = match rt.extension::<Class>() {
        Some(class) => class.port,
        None => return rt.throw_type("the binding is not loaded"),
    };
    // The library gives the class what it needs to be an event target.
    let env = env(rt);
    let oninit = symbol_key(env.symbol("oninit"));
    let proto = crate::support::prototype_of(rt, class);
    if rt.ordinary_property(proto, oninit).is_none() {
        let id = rt.string_value("internal/worker/io");
        rt.call(env.require, Value::UNDEFINED, &[id])?;
    }
    let port = wrap::new_handle(
        rt,
        class,
        "MESSAGEPORT",
        Port {
            id,
            end: Some(end.clone()),
            is_receiving: false,
        },
    );
    lock(&end.state).owner = Some((rt.host_sender(), id));
    wrap::set_active(rt, port, true);
    let init = rt.get(port, oninit)?;
    if is_callable(init) {
        rt.call(init, port.into(), &[])?;
    }
    Ok(port)
}

/// Takes the end out of a port, which is closed then.
fn detach_port(rt: &mut Runtime, port: Object) -> Result<Arc<End>> {
    let state = wrap::state_of::<Port>(port).expect("checked before");
    let Some(end) = state.end.take() else {
        return throw_data_clone(rt, "MessagePort in transfer list is already detached");
    };
    lock(&end.state).owner = None;
    wrap::close_handle(rt, port, Value::UNDEFINED)?;
    Ok(end)
}

fn port_arg<'a>(args: &Args, i: usize) -> Option<&'a mut Port> {
    args.get(i).as_object().and_then(wrap::state_of::<Port>)
}

/// Something is in the queue of port `id` of this runtime.
fn arrived(rt: &mut Runtime, id: u64) {
    let port = env(rt)
        .event_loop
        .handles
        .iter()
        .copied()
        .find(|h| wrap::state_of::<Port>(*h).is_some_and(|p| p.id == id));
    if let Some(port) = port {
        process(rt, port, false);
    }
}

/// Emits the messages in a port's queue, if it is listening or `force` is on.
fn process(rt: &mut Runtime, port: Object, force: bool) {
    let Some(state) = wrap::state_of::<Port>(port) else {
        return;
    };
    let Some(end) = state.end.clone() else { return };
    // What is sent meanwhile waits for the next turn, beyond a good number.
    let limit = lock(&end.state).queue.len().max(1000);
    for _ in 0..limit {
        if state.end.is_none() {
            return;
        }
        // Messages wait for a listener; the end of the other side does not.
        let entry = {
            let mut queue = lock(&end.state);
            match queue.queue.front() {
                Some(Entry::Message(_)) if !state.is_receiving && !force => None,
                _ => queue.queue.pop_front(),
            }
        };
        match entry {
            None => return,
            Some(Entry::Close) => {
                let _ = wrap::close_handle(rt, port, Value::UNDEFINED);
                return;
            }
            Some(Entry::Message(message)) => {
                let read = message.read(rt);
                let (value, ports, kind) = match rt.catch(read) {
                    Ok(Ok((value, ports))) => (value, ports, "message"),
                    Ok(Err(error)) => (error, List::new(rt), "messageerror"),
                    Err(_) => return,
                };
                let ports = if ports.is_empty() {
                    Value::UNDEFINED
                } else {
                    ports.into_array(rt).into()
                };
                let exports = rt.extension::<PerContext>().expect("made at the start").0;
                let emit = rt
                    .get_str(exports, "emitMessage")
                    .unwrap_or(Value::UNDEFINED);
                let kind = rt.string_value(kind);
                let ids = wrap::data(port).expect("a handle").ids;
                call_back(rt, port, emit, &[value, ports, kind], ids);
            }
        }
    }
    // The rest needs another push.
    let id = state.id;
    rt.host_sender().send(move |rt| {
        arrived(rt, id);
        Ok(())
    });
}

/// `port.postMessage(value, transfer)`, where the second may also be options.
fn post_message(rt: &mut Runtime, args: &Args) -> Result {
    if args.is_empty() {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_MISSING_ARGS",
            "Not enough arguments to MessagePort.postMessage",
        );
    }
    let Some(port) = args
        .this
        .as_object()
        .filter(|o| wrap::state_of::<Port>(*o).is_some())
    else {
        return rt.throw_type("Illegal invocation");
    };
    let given = args.get(1);
    let transfer = match given.as_object() {
        None if given.is_nullish() => List::new(rt),
        None => {
            return throw_code(
                rt,
                ErrorKind::Type,
                "ERR_INVALID_ARG_TYPE",
                "Optional transferList argument must be an iterable",
            );
        }
        Some(object) => {
            let iterator = symbol_key(rt.symbols.iterator);
            if is_callable(rt.get(object, iterator)?) {
                rt.iterate_to_list(given)?
            } else {
                let list = rt.get_str(object, "transfer")?;
                if list.is_nullish() {
                    List::new(rt)
                } else {
                    let is_iterable = match list.as_object() {
                        Some(list) => is_callable(rt.get(list, iterator)?),
                        None => false,
                    };
                    if !is_iterable {
                        return throw_code(
                            rt,
                            ErrorKind::Type,
                            "ERR_INVALID_ARG_TYPE",
                            "Optional options.transfer argument must be an iterable",
                        );
                    }
                    rt.iterate_to_list(list)?
                }
            }
        }
    };
    let message = Message::new(rt, args.get(0), transfer, Some(port))?;
    let Some(end) = wrap::state_of::<Port>(port).and_then(|p| p.end.clone()) else {
        return Ok(Value::UNDEFINED);
    };
    let mut others = end.others();
    let last = others.pop();
    for other in others {
        match message.copy() {
            Some(copy) => other.put(Entry::Message(copy)),
            None => {
                return throw_data_clone(
                    rt,
                    "Transferables cannot be used with multiple destinations.",
                );
            }
        }
    }
    let sent = last.is_some();
    if let Some(last) = last {
        last.put(Entry::Message(message));
    }
    Ok(sent.into())
}

// ---------------------------------------------------------------------------
// The binding

pub static BINDING: Binding = Binding {
    name: "messaging",
    init,
};

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    let forbidden: NativeFn = |rt, _| {
        throw_code(
            rt,
            ErrorKind::Type,
            "ERR_CONSTRUCT_CALL_INVALID",
            "Constructor cannot be called",
        )
    };
    let class = wrap::define_class(
        rt,
        target,
        "MessagePort",
        Parent::Handle,
        forbidden,
        &[
            ("postMessage", post_message),
            ("start", |rt, args| {
                let port = object_this(rt, args)?;
                if let Some(state) = wrap::state_of::<Port>(port).filter(|p| p.end.is_some()) {
                    state.is_receiving = true;
                    let id = state.id;
                    rt.host_sender().send(move |rt| {
                        arrived(rt, id);
                        Ok(())
                    });
                }
                Ok(Value::UNDEFINED)
            }),
        ],
    );
    rt.set_extension(Class { port: class });
    let channel: NativeFn = |rt, args| {
        if !args.is_construct() {
            let message = "Cannot call constructor without `new`";
            return throw_code(rt, ErrorKind::Type, "ERR_CONSTRUCT_CALL_REQUIRED", message);
        }
        let proto = crate::support::new_target_prototype(rt, args)?;
        let object = rt.new_object_with_proto(Some(proto));
        let (one, other) = new_channel();
        for (name, end) in [("port1", one), ("port2", other)] {
            let port = new_port(rt, end)?;
            set(rt, object, name, port.into());
        }
        Ok(object.into())
    };
    let channel = crate::support::class(rt, "MessageChannel", None, channel, &[]);
    set(rt, target, "MessageChannel", channel.into());
    methods(
        rt,
        target,
        &[
            ("exposeLazyDOMExceptionProperty", |rt, args| {
                let target = object_arg(rt, args, 0)?;
                rt.define_lazy(target, "DOMException", attr::HIDDEN, |rt| {
                    dom_exception_class(rt).unwrap_or(Value::UNDEFINED)
                });
                Ok(Value::UNDEFINED)
            }),
            ("stopMessagePort", |_, args| {
                if let Some(port) = port_arg(args, 0) {
                    port.is_receiving = false;
                }
                Ok(Value::UNDEFINED)
            }),
            ("drainMessagePort", |rt, args| {
                if port_arg(args, 0).is_some() {
                    process(rt, args.get(0).as_object().expect("a port"), true);
                }
                Ok(Value::UNDEFINED)
            }),
            ("checkMessagePort", |_, args| {
                Ok(port_arg(args, 0).is_some().into())
            }),
            ("receiveMessageOnPort", |rt, args| {
                let Some(port) = port_arg(args, 0) else {
                    return Ok(Value::UNDEFINED);
                };
                let nothing = env(rt).symbol("no_message_symbol").into();
                let Some(end) = port.end.clone() else {
                    return Ok(nothing);
                };
                let message = {
                    let mut state = lock(&end.state);
                    match state.queue.front() {
                        Some(Entry::Message(_)) => state.queue.pop_front(),
                        _ => None,
                    }
                };
                match message {
                    Some(Entry::Message(message)) => Ok(message.read(rt)?.0),
                    _ => Ok(nothing),
                }
            }),
            ("moveMessagePortToContext", |rt, args| {
                let port = object_arg(rt, args, 0)?;
                if port_arg(args, 0).is_none_or(|p| p.end.is_none()) {
                    return throw_code(
                        rt,
                        ErrorKind::Error,
                        "ERR_CLOSED_MESSAGE_PORT",
                        "Cannot send data on closed MessagePort",
                    );
                }
                let end = detach_port(rt, port)?;
                let realm = super::contextify::realm_arg(rt, args.get(1))?;
                rt.in_realm(realm, |rt| new_port(rt, end)).map(Value::from)
            }),
            ("setDeserializerCreateObjectFunction", |rt, args| {
                env(rt).callbacks.deserialize_object = args.get(0);
                Ok(Value::UNDEFINED)
            }),
            ("broadcastChannel", |rt, args| {
                let name = string_arg(rt, args, 0)?;
                let end = broadcast_end(&name);
                Ok(new_port(rt, end)?.into())
            }),
            ("structuredClone", structured_clone),
        ],
    );
    rt.define_lazy(target, "DOMException", attr::ALL, |rt| {
        dom_exception_class(rt).unwrap_or(Value::UNDEFINED)
    });
    Ok(())
}

fn object_this(rt: &mut Runtime, args: &Args) -> Result<Object> {
    match args.this.as_object() {
        Some(o) => Ok(o),
        None => rt.throw_type("Illegal invocation"),
    }
}
