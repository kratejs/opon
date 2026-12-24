//! `$262.agent`: threads with a runtime each, as test262's INTERPRETING.md
//! describes them.

use crate::test262::{add_host, describe};
use opon_vm::code::Source;
use opon_vm::convert::Hint;
use opon_vm::eval::ScriptOptions;
use opon_vm::host_events::HostSender;
use opon_vm::object::Object;
use opon_vm::realm::Realm;
use opon_vm::shape::attr;
use opon_vm::typed_array::{SharedBufferData, Storage};
use opon_vm::{Args, Result, Runtime, Value};
use std::cell::RefCell;
use std::cell::{Cell, OnceCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Reports = Arc<Mutex<VecDeque<String>>>;

/// An agent as the main thread sees it.
struct Agent {
    sender: HostSender,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// What a broadcast carries.
#[derive(Clone)]
struct Broadcast {
    storage: Arc<Storage>,
    growable: bool,
    number: Number,
}
#[derive(Clone, Copy)]
enum Number {
    Int(i32),
    Big(i64),
}

thread_local! {
    /// The agents of the running test, on the main thread.
    static AGENTS: RefCell<Vec<Agent>> = const { RefCell::new(Vec::new()) };
    static REPORTS: OnceCell<Reports> = const { OnceCell::new() };
    /// On an agent's thread: the function that waits for a broadcast, and
    /// broadcasts that came before it.
    static RECEIVER: Cell<bool> = const { Cell::new(false) };
    static INBOX: RefCell<VecDeque<(Broadcast, Sender<()>)>> = const { RefCell::new(VecDeque::new()) };
    static LEFT: Cell<bool> = const { Cell::new(false) };
}

fn reports() -> Reports {
    REPORTS.with(|r| r.get_or_init(Reports::default).clone())
}

/// Where an agent keeps the function `receiveBroadcast` got: on its own
/// `$262.agent`, under a name no test uses.
const CALLBACK: &str = "%receiver%";

pub(crate) fn new_object(rt: &mut Runtime) -> Object {
    let agent = rt.new_object();
    rt.define_methods(
        agent,
        &[
            ("start", 1, start),
            ("broadcast", 2, broadcast),
            ("getReport", 0, get_report),
            ("sleep", 1, sleep),
            ("monotonicNow", 0, monotonic_now),
        ],
    );
    agent
}

pub(crate) fn any_running() -> bool {
    AGENTS.with_borrow(|a| a.iter().any(|a| !a.thread.is_finished()))
}

/// Ends every agent, whatever it is doing, and forgets its reports.
pub(crate) fn stop_all() {
    let agents = AGENTS.take();
    for agent in &agents {
        agent.stop.store(true, Ordering::Relaxed);
        // Wakes it if it waits for an event.
        agent.sender.send(|_| Ok(()));
    }
    for agent in agents {
        if agent.thread.join().is_err() {
            eprintln!("an agent panicked");
        }
    }
    reports().lock().unwrap().clear();
}

fn start(rt: &mut Runtime, args: &Args) -> Result {
    let source = opon_vm::eval::to_wtf8(rt.to_string(args.get(0))?);
    let reports = reports();
    let stop = Arc::new(AtomicBool::new(false));
    let (running, wait_until_running) = channel();
    let should_stop = stop.clone();
    let thread = std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || run(source, reports, should_stop, running))
        .expect("the system can start a thread");
    let sender = wait_until_running
        .recv()
        .expect("sent before anything can fail");
    AGENTS.with_borrow_mut(|a| {
        a.push(Agent {
            sender,
            stop,
            thread,
        })
    });
    Ok(Value::UNDEFINED)
}

/// The body of an agent's thread.
fn run(source: Vec<u8>, reports: Reports, stop: Arc<AtomicBool>, running: Sender<HostSender>) {
    REPORTS.with(|r| r.set(reports).ok());
    let mut rt = Runtime::new();
    let realm = rt.new_realm();
    let should_stop = stop.clone();
    rt.hooks.interrupt = Some(Box::new(move || should_stop.load(Ordering::Relaxed)));
    rt.enter(|rt| add_agent_host(rt, realm));
    running
        .send(rt.host_sender())
        .expect("the main thread waits for this");
    let source = Source::new("<agent>", source);
    let mut result = rt.eval_script(&source, &ScriptOptions::default()).map(drop);
    loop {
        result = result.and_then(|()| rt.run_jobs());
        if result.is_ok() {
            result = rt.enter(deliver);
        }
        if stop.load(Ordering::Relaxed) || LEFT.get() || result.is_err() {
            break;
        }
        // It may be waiting for something that no one here knows of, such
        // as a notification. `stop_all` ends that.
        rt.wait_for_host_event(None);
    }
    // Lets a broadcast that nobody will take go on.
    INBOX.take();
    if result.is_err() && !stop.load(Ordering::Relaxed) {
        let error = rt.take_exception();
        let (name, message) = rt.enter(|rt| describe(rt, error));
        eprintln!(
            "agent: {}: {}",
            name.unwrap_or_default(),
            message.unwrap_or_default()
        );
    }
}

fn add_agent_host(rt: &mut Runtime, realm: Realm) {
    let host = add_host(rt, realm);
    rt.in_realm(realm, |rt| {
        let agent = rt.new_object();
        rt.define_methods(
            agent,
            &[
                ("receiveBroadcast", 1, receive_broadcast),
                ("report", 1, report),
                ("sleep", 1, sleep),
                ("leaving", 0, leaving),
                ("monotonicNow", 0, monotonic_now),
            ],
        );
        rt.define_builtin(host, "agent", agent.into(), attr::HIDDEN);
    });
}

fn receive_broadcast(rt: &mut Runtime, args: &Args) -> Result {
    let Some(agent) = args.this.as_object() else {
        return rt.throw_type("receiveBroadcast needs its agent");
    };
    rt.define_builtin(agent, CALLBACK, args.get(0), attr::HIDDEN);
    RECEIVER.set(true);
    Ok(Value::UNDEFINED)
}

/// Hands a broadcast that has arrived to the function that waits for it.
fn deliver(rt: &mut Runtime) -> Result<()> {
    if !RECEIVER.get() {
        return Ok(());
    }
    let Some((message, taken)) = INBOX.with_borrow_mut(VecDeque::pop_front) else {
        return Ok(());
    };
    RECEIVER.set(false);
    let global = rt.realm.global;
    let host = rt
        .get_str(global, "$262")?
        .as_object()
        .expect("the test left it alone");
    let agent = rt
        .get_str(host, "agent")?
        .as_object()
        .expect("the test left it alone");
    let callback = rt.get_str(agent, CALLBACK)?;
    let buffer = rt.new_shared_buffer(message.storage, message.growable);
    let number = match message.number {
        Number::Int(n) => Value::int(n),
        Number::Big(n) => opon_vm::bigint::from_i64(rt, n),
    };
    // Lets the broadcaster go on; the callback may block for long.
    drop(taken);
    rt.call(callback, Value::UNDEFINED, &[buffer.into(), number])?;
    Ok(())
}

fn broadcast(rt: &mut Runtime, args: &Args) -> Result {
    let buffer = args
        .get(0)
        .as_object()
        .and_then(|o| o.data::<SharedBufferData>());
    let Some(buffer) = buffer else {
        return rt.throw_type("broadcast needs a SharedArrayBuffer");
    };
    let number = rt.to_primitive(args.get(1), Hint::Number)?;
    let number = if number.is_bigint() {
        Number::Big(opon_vm::bigint::int(number).to_i64_wrapping())
    } else {
        Number::Int(rt.to_int32(number)?)
    };
    let message = Broadcast {
        storage: buffer.storage.clone(),
        growable: buffer.growable,
        number,
    };
    let (taken, wait_until_taken) = channel();
    AGENTS.with_borrow(|agents| {
        for agent in agents {
            let (message, taken) = (message.clone(), taken.clone());
            // An agent that has ended drops the message, and `taken`.
            agent.sender.send(move |_| {
                INBOX.with_borrow_mut(|inbox| inbox.push_back((message, taken)));
                Ok(())
            });
        }
    });
    drop(taken);
    // Ends when every agent has taken the message or dropped it.
    while wait_until_taken.recv().is_ok() {}
    Ok(Value::UNDEFINED)
}

fn report(rt: &mut Runtime, args: &Args) -> Result {
    let text = rt.to_string(args.get(0))?.to_rust_string();
    reports().lock().unwrap().push_back(text);
    Ok(Value::UNDEFINED)
}
fn get_report(rt: &mut Runtime, _: &Args) -> Result {
    let report = reports().lock().unwrap().pop_front();
    Ok(report.map_or(Value::NULL, |r| rt.string_value(&r)))
}

fn sleep(rt: &mut Runtime, args: &Args) -> Result {
    let ms = rt.to_number(args.get(0))?;
    std::thread::sleep(Duration::try_from_secs_f64(ms.max(0.0) / 1000.0).unwrap_or_default());
    Ok(Value::UNDEFINED)
}
fn leaving(_: &mut Runtime, _: &Args) -> Result {
    LEFT.set(true);
    Ok(Value::UNDEFINED)
}
fn monotonic_now(_: &mut Runtime, _: &Args) -> Result {
    // Every agent has to count from the same moment.
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed();
    Ok(Value::number(elapsed.as_secs_f64() * 1000.0))
}
