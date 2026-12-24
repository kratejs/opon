//! `fs_dir`: reading a directory piece by piece.

use super::request::{Done, Failure, Outcome, simple};
use super::{cstring, encoding_arg, entry_type};
use crate::encoding::Encoding;
use crate::support::{Binding, bytes_arg, methods, number_arg};
use crate::uv;
use crate::wrap::{self, Parent, WrapState};
use opon_vm::cell::Kind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::sync::{Arc, Mutex, PoisonError};

/// An open directory. Null once it is closed.
pub struct Directory(*mut libc::DIR);
// SAFETY: the stream belongs to one thread at a time, under the lock below.
unsafe impl Send for Directory {}
impl Directory {
    fn close(&mut self) -> i32 {
        let stream = std::mem::replace(&mut self.0, std::ptr::null_mut());
        if stream.is_null() {
            return 0;
        }
        // SAFETY: it was open and nobody can use it any more.
        if unsafe { libc::closedir(stream) } == 0 {
            0
        } else {
            uv::last_error()
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        self.close();
    }
}

struct DirHandle(Arc<Mutex<Directory>>);
impl WrapState for DirHandle {}

struct Class(Object);
impl NativeData for Class {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.into());
    }
}

pub static BINDING: Binding = Binding {
    name: "fs_dir",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("opendir", |rt, args| {
                    let path = bytes_arg(rt, args.get(0))?;
                    let request = args.get(2);
                    simple(rt, request, move || open(&path))
                }),
                ("opendirSync", |rt, args| {
                    let path = bytes_arg(rt, args.get(0))?;
                    simple(rt, Value::UNDEFINED, move || open(&path))
                }),
            ],
        );
        let class = wrap::define_class(
            rt,
            target,
            "DirHandle",
            Parent::Async,
            |rt, _| crate::support::illegal(rt),
            &[("read", read), ("close", close)],
        );
        rt.set_extension(Class(class));
        Ok(())
    },
};

pub fn new(rt: &mut Runtime, directory: Directory) -> Object {
    let class = rt.extension::<Class>().expect("the binding is loaded").0;
    wrap::new_request(
        rt,
        class,
        "DIRHANDLE",
        DirHandle(Arc::new(Mutex::new(directory))),
    )
}

fn open(path: &[u8]) -> Done {
    let name = cstring(path, "opendir")?;
    // SAFETY: a valid string.
    let stream = unsafe { libc::opendir(name.as_ptr()) };
    if stream.is_null() {
        return Err(Failure::new(uv::last_error(), "opendir").at(path));
    }
    Ok(Outcome::Directory(Directory(stream)))
}

/// (encoding, how many, request)
fn read(rt: &mut Runtime, args: &Args) -> Result {
    let directory = wrap::state::<DirHandle>(rt, args.this)?.0.clone();
    let encoding = encoding_arg(args, 0);
    let count = (number_arg(args, 1) as usize).max(1);
    let request = args.get(2);
    simple(rt, request, move || {
        read_entries(&directory, count, encoding)
    })
}

fn read_entries(directory: &Mutex<Directory>, count: usize, encoding: Encoding) -> Done {
    let directory = directory.lock().unwrap_or_else(PoisonError::into_inner);
    if directory.0.is_null() {
        return Err(Failure::new(uv::EBADF, "scandir"));
    }
    let mut entries = Vec::new();
    while entries.len() < count {
        // SAFETY: the stream is open; an entry is copied before the next read.
        unsafe {
            *libc::__errno_location() = 0;
            let entry = libc::readdir(directory.0);
            if entry.is_null() {
                let errno = uv::last_error();
                if errno != 0 {
                    return Err(Failure::new(errno, "scandir"));
                }
                break;
            }
            let name = std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes();
            if name != b"." && name != b".." {
                entries.push((name.to_vec(), entry_type((*entry).d_type)));
            }
        }
    }
    Ok(Outcome::Stream(
        (!entries.is_empty()).then_some(entries),
        encoding,
    ))
}

fn close(rt: &mut Runtime, args: &Args) -> Result {
    let directory = wrap::state::<DirHandle>(rt, args.this)?.0.clone();
    let request = args.get(0);
    simple(rt, request, move || {
        match directory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close()
        {
            0 => Ok(Outcome::Nothing),
            errno => Err(Failure::new(errno, "closedir")),
        }
    })
}
