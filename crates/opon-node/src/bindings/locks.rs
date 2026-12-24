//! `locks`: the Web Locks API. Locks belong to the process, so that threads
//! share them: one table holds who has what, and each runtime keeps the
//! callbacks and promises of its own requests.

use crate::async_hooks::in_scope;
use crate::env::env;
use crate::support::{Binding, bool_arg, methods, push, set, set_string};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::host_events::HostSender;
use opon_vm::object::NativeData;
use opon_vm::string::Text;
use opon_vm::{Args, JsString, Object, Result, Runtime, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The message of the error that the library turns into an `AbortError`.
const STOLEN: &str = "LOCK_STOLEN";

pub static BINDING: Binding = Binding {
    name: "locks",
    init: |rt, target| {
        set_string(rt, target, "LOCK_MODE_SHARED", "shared");
        set_string(rt, target, "LOCK_MODE_EXCLUSIVE", "exclusive");
        set_string(rt, target, "LOCK_STOLEN_ERROR", STOLEN);
        methods(rt, target, &[("request", request), ("query", query)]);
        let id = {
            let mut table = table();
            table.last_id += 1;
            table.last_id
        };
        rt.set_extension(Client {
            id,
            requests: HashMap::new(),
        });
        Ok(())
    },
};

// --- The table of the process -----------------------------------------------------

/// A lock, or the wish for one.
#[derive(Clone)]
struct Lock {
    id: u64,
    client: u64,
    sender: HostSender,
    name: Vec<u16>,
    client_id: Vec<u16>,
    is_exclusive: bool,
    is_steal: bool,
    if_available: bool,
}
struct Table {
    last_id: u64,
    held: Vec<Lock>,
    pending: VecDeque<Lock>,
}
static TABLE: Mutex<Table> = Mutex::new(Table {
    last_id: 0,
    held: Vec::new(),
    pending: VecDeque::new(),
});

fn table() -> MutexGuard<'static, Table> {
    // Nothing panics halfway through a change.
    TABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a runtime does next.
enum Step {
    /// Calls the callback of a request with its lock, after the locks that it
    /// steals are gone.
    Grant(Lock, Vec<Lock>),
    /// Calls it without one, as it does not want to wait.
    Refuse(Lock),
}

impl Table {
    /// The next request of `client` that something can be done about. Others
    /// that come first and could go on are added to `wake`.
    fn next_step(&mut self, client: u64, wake: &mut Vec<HostSender>) -> Option<Step> {
        // Names that an earlier request waits for: later ones queue behind it.
        let mut waiting: HashSet<&[u16]> = HashSet::new();
        let mut found = None;
        for (i, request) in self.pending.iter().enumerate() {
            let name = &*request.name;
            let is_free = request.is_steal
                || !waiting.contains(name)
                    && !self
                        .held
                        .iter()
                        .any(|h| h.name == name && (h.is_exclusive || request.is_exclusive));
            if is_free || request.if_available {
                if request.client == client {
                    found = Some((i, is_free));
                    break;
                }
                // Only those that can go on are woken. Waking all would have
                // two threads with blocked requests wake each other for ever.
                if !wake.iter().any(|s| s.is_same(&request.sender)) {
                    wake.push(request.sender.clone());
                }
                if !is_free {
                    continue;
                }
            }
            waiting.insert(name);
        }
        let (i, is_free) = found?;
        let request = self.pending.remove(i).expect("just found");
        if !is_free {
            return Some(Step::Refuse(request));
        }
        let mut stolen = Vec::new();
        if request.is_steal {
            stolen.extend(self.held.extract_if(.., |h| h.name == request.name));
        }
        self.held.push(request.clone());
        Some(Step::Grant(request, stolen))
    }
}

// --- The side of a runtime ----------------------------------------------------------

struct Request {
    callback: Value,
    /// The promise that `request` returned.
    released: Object,
}
struct Client {
    id: u64,
    requests: HashMap<u64, Request>,
}
impl NativeData for Client {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        for request in self.requests.values() {
            marker.values(&[request.callback, request.released.into()]);
        }
    }
}
impl Drop for Client {
    /// The runtime ends: others get what it had.
    fn drop(&mut self) {
        let mut table = table();
        table.held.retain(|l| l.client != self.id);
        table.pending.retain(|l| l.client != self.id);
        let mut wake: Vec<HostSender> = Vec::new();
        for request in &table.pending {
            if !wake.iter().any(|s| s.is_same(&request.sender)) {
                wake.push(request.sender.clone());
            }
        }
        drop(table);
        wake_up(&wake);
    }
}

fn wake_up(senders: &[HostSender]) {
    for sender in senders {
        sender.send(|rt| {
            from_outside(rt, process_queue);
            Ok(())
        });
    }
}

/// Runs `f` as a callback of the event loop.
fn from_outside(rt: &mut Runtime, f: impl FnOnce(&mut Runtime) -> Result<()>) {
    let process = env(rt).process.into();
    let result = in_scope(rt, process, Default::default(), |rt| {
        f(rt).map(|()| Value::UNDEFINED)
    });
    crate::errors::report_if_failed(rt, result);
}

fn units(s: JsString) -> Vec<u16> {
    match s.text() {
        Text::Latin1(text) => text.iter().map(|&b| b.into()).collect(),
        Text::Utf16(text) => text.to_vec(),
    }
}

/// (name, clientId, mode, steal, ifAvailable, callback). Returns a promise
/// for the result of the callback, which is settled when the lock is released.
fn request(rt: &mut Runtime, args: &Args) -> Result {
    let [name, client_id] = [rt.to_string(args.get(0))?, rt.to_string(args.get(1))?];
    let mode = rt.to_string(args.get(2))?.to_rust_string();
    let released = rt.new_promise();
    let mut client = rt.extension::<Client>().expect("made with the binding");
    {
        let mut table = table();
        table.last_id += 1;
        let id = table.last_id;
        client.requests.insert(
            id,
            Request {
                callback: args.get(5),
                released,
            },
        );
        let lock = Lock {
            id,
            client: client.id,
            sender: rt.host_sender(),
            name: units(name),
            client_id: units(client_id),
            is_exclusive: mode != "shared",
            is_steal: bool_arg(args, 3),
            if_available: bool_arg(args, 4),
        };
        if lock.is_steal {
            table.pending.push_front(lock);
        } else {
            table.pending.push_back(lock);
        }
    }
    process_queue(rt)?;
    Ok(released.into())
}

/// Does everything there is to do for this runtime's requests.
fn process_queue(rt: &mut Runtime) -> Result<()> {
    let id = rt.extension::<Client>().expect("made with the binding").id;
    loop {
        let mut wake = Vec::new();
        let step = table().next_step(id, &mut wake);
        wake_up(&wake);
        match step {
            None => return Ok(()),
            Some(Step::Refuse(lock)) => call(rt, &lock, false)?,
            Some(Step::Grant(lock, stolen)) => {
                for old in stolen {
                    if old.client == id {
                        reject_stolen(rt, old.id);
                    } else {
                        let sender = old.sender.clone();
                        sender.send(move |rt| {
                            from_outside(rt, |rt| {
                                reject_stolen(rt, old.id);
                                Ok(())
                            });
                            Ok(())
                        });
                    }
                }
                call(rt, &lock, true)?;
            }
        }
    }
}

fn reject_stolen(rt: &mut Runtime, id: u64) {
    let mut client = rt.extension::<Client>().expect("made with the binding");
    // It may have been released in the meantime.
    let Some(request) = client.requests.remove(&id) else {
        return;
    };
    let error = rt.new_error(opon_vm::error::ErrorKind::Error, STOLEN);
    rt.reject_promise(request.released, error.into());
}

/// Calls the callback of a request with its lock, or with null.
fn call(rt: &mut Runtime, lock: &Lock, is_granted: bool) -> Result<()> {
    let mut client = rt.extension::<Client>().expect("made with the binding");
    let Some(&Request { callback, released }) = client.requests.get(&lock.id) else {
        return Ok(());
    };
    let argument = if is_granted {
        describe(rt, lock).into()
    } else {
        Value::NULL
    };
    let result = rt.call(callback, Value::UNDEFINED, &[argument]);
    let result = rt.catch(result)?;
    if !is_granted {
        client.requests.remove(&lock.id);
        match result {
            Ok(value) => rt.resolve_promise(released, value),
            Err(error) => rt.reject_promise(released, error),
        }
        return Ok(());
    }
    let promise = match result {
        Ok(value) => {
            let promise = rt.promise_resolve(value);
            rt.catch(promise)?
        }
        Err(error) => Err(error),
    };
    match promise {
        Ok(promise) => {
            // Ids stay far below 2^53.
            rt.promise_callback(promise, settled, Value::number(lock.id as f64));
            Ok(())
        }
        Err(error) => release(rt, lock.id, error, true),
    }
}
fn settled(rt: &mut Runtime, id: Value, value: Value, rejected: bool) -> Result<()> {
    release(rt, id.as_number() as u64, value, rejected)
}

/// Gives a lock back and settles the promise of its request.
fn release(rt: &mut Runtime, id: u64, value: Value, rejected: bool) -> Result<()> {
    table().held.retain(|l| l.id != id);
    let mut client = rt.extension::<Client>().expect("made with the binding");
    // A stolen lock is settled already.
    if let Some(request) = client.requests.remove(&id) {
        if rejected {
            rt.reject_promise(request.released, value);
        } else {
            rt.resolve_promise(request.released, value);
        }
    }
    process_queue(rt)
}

/// A `LockInfo`.
fn describe(rt: &mut Runtime, lock: &Lock) -> Object {
    let object = rt.new_object();
    let name = rt.new_utf16(&lock.name);
    set(rt, object, "name", name.into());
    set_string(
        rt,
        object,
        "mode",
        if lock.is_exclusive {
            "exclusive"
        } else {
            "shared"
        },
    );
    let client_id = rt.new_utf16(&lock.client_id);
    set(rt, object, "clientId", client_id.into());
    object
}

/// A promise for `{ held, pending }`.
fn query(rt: &mut Runtime, _: &Args) -> Result {
    let (held, pending) = {
        let table = table();
        (
            table.held.clone(),
            table.pending.iter().cloned().collect::<Vec<_>>(),
        )
    };
    let result = rt.new_object();
    for (key, locks) in [("held", held), ("pending", pending)] {
        let list = rt.new_array();
        set(rt, result, key, list.into());
        for lock in &locks {
            let lock = describe(rt, lock);
            push(rt, list, lock.into());
        }
    }
    let promise = rt.new_promise();
    rt.resolve_promise(promise, result.into());
    Ok(promise.into())
}
