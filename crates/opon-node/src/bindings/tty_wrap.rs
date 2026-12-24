//! `tty_wrap`: terminals.

use crate::stream::{self, Stream, this};
use crate::support::{Binding, int_arg, methods, set, set_number};
use crate::uv;
use crate::wrap;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::Mutex;

pub static BINDING: Binding = Binding {
    name: "tty_wrap",
    init,
};

/// The settings of the terminal before the first change, for the end of the
/// process.
static ORIGINAL: Mutex<Option<(i32, libc::termios)>> = Mutex::new(None);

struct Tty {
    mode: i32,
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[("isTTY", |_, args| {
            let fd = int_arg(args, 0);
            // SAFETY: a plain number.
            Ok((unsafe { libc::isatty(fd) } == 1).into())
        })],
    );
    for (name, value) in [
        ("UV_TTY_MODE_NORMAL", 0.0),
        ("UV_TTY_MODE_IO", 2.0),
        ("UV_TTY_MODE_RAW_VT", 3.0),
    ] {
        set_number(rt, target, name, value);
    }
    let class = stream::class(
        rt,
        "TTY",
        construct,
        &[
            ("getWindowSize", get_window_size),
            ("setRawMode", set_raw_mode),
        ],
    );
    set(rt, target, "TTY", class.into());
    Ok(())
}

/// (fd, ctx): an error goes into `ctx`.
fn construct(rt: &mut Runtime, args: &Args) -> Result {
    let fd = int_arg(args, 0);
    // SAFETY: a plain number.
    if unsafe { libc::isatty(fd) } != 1 {
        if let Some(ctx) = args.get(1).as_object() {
            uv::fill_context(rt, ctx, uv::EINVAL, "uv_tty_init");
        }
        return Ok(Value::UNDEFINED);
    }
    // The flags of a descriptor belong to everybody who shares it, such as the
    // shell. A terminal opened again has its own.
    let own = reopen(fd);
    let mut stream = Stream::new(own.unwrap_or(fd), Tty { mode: 0 });
    match own {
        Some(own) => stream::set_nonblocking(own, true),
        None => (stream.is_blocking, stream.owns_fd) = (true, false),
    }
    wrap::construct_handle(rt, args, "TTYWRAP", stream)
}

fn reopen(fd: i32) -> Option<i32> {
    let mut name = [0; 256];
    // SAFETY: room for the name; the new descriptor is the caller's.
    unsafe {
        if libc::ttyname_r(fd, name.as_mut_ptr(), name.len()) != 0 {
            return None;
        }
        let mode = libc::fcntl(fd, libc::F_GETFL) & libc::O_ACCMODE;
        let own = libc::open(name.as_ptr(), mode | libc::O_CLOEXEC | libc::O_NOCTTY);
        (own >= 0).then_some(own)
    }
}

/// Fills in `[columns, rows]`.
fn get_window_size(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let fd = wrap::state_of::<Stream>(object).expect("checked").fd;
    let Some(size) = window_size(fd) else {
        return Ok(uv::last_error().into());
    };
    if let Some(list) = args.get(0).as_object() {
        rt.set_index(list, 0, (size.0 as i32).into())?;
        rt.set_index(list, 1, (size.1 as i32).into())?;
    }
    Ok(Value::int(0))
}
pub fn window_size(fd: i32) -> Option<(u16, u16)> {
    // SAFETY: room for the answer.
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        (libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) == 0).then_some((size.ws_col, size.ws_row))
    }
}

fn set_raw_mode(rt: &mut Runtime, args: &Args) -> Result {
    let object = this(rt, args)?;
    let stream = wrap::state_of::<Stream>(object).expect("checked");
    let mode = int_arg(args, 0);
    let Some(tty) = stream.extra.downcast_mut::<Tty>() else {
        return rt.throw_type("Illegal invocation");
    };
    if tty.mode == mode {
        return Ok(Value::int(0));
    }
    let mut original = ORIGINAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: room for the settings, which the system fills in.
    let failed = unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(stream.fd, &mut settings) != 0 {
            true
        } else {
            let first = original.get_or_insert((stream.fd, settings)).1;
            settings = first;
            match mode {
                // Raw input, but line ends go on as before.
                1 | 3 => {
                    settings.c_iflag &=
                        !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
                    settings.c_oflag |= libc::ONLCR;
                    settings.c_cflag |= libc::CS8;
                    settings.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
                    settings.c_cc[libc::VMIN] = 1;
                    settings.c_cc[libc::VTIME] = 0;
                }
                2 => libc::cfmakeraw(&mut settings),
                _ => {}
            }
            libc::tcsetattr(stream.fd, libc::TCSADRAIN, &settings) != 0
        }
    };
    if failed {
        return Ok(uv::last_error().into());
    }
    tty.mode = mode;
    Ok(Value::int(0))
}

/// Gives the terminal its settings back.
pub fn restore() {
    let mut original = ORIGINAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((fd, settings)) = original.take() {
        // SAFETY: valid settings; a descriptor that is closed by now is
        // refused, and then one of the standard ones will do.
        unsafe {
            if libc::tcsetattr(fd, libc::TCSANOW, &settings) != 0 {
                (0..3).any(|fd| libc::tcsetattr(fd, libc::TCSANOW, &settings) == 0);
            }
        }
    }
}
