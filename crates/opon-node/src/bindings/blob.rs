//! `blob`: immutable bytes, in memory or in a file, and `blob:` URLs.

use crate::support::{Binding, class, methods, number_arg, slice_of, string_arg, throw_plain};
use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData};
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Pieces that slices share.
#[derive(Clone)]
enum Piece {
    Memory {
        bytes: Arc<Vec<u8>>,
        start: usize,
        end: usize,
    },
    /// A part of a file, which must not have changed since.
    File {
        path: Arc<Vec<u8>>,
        start: u64,
        end: u64,
        modified: (i64, i64),
        size: u64,
    },
}
impl Piece {
    fn len(&self) -> u64 {
        match self {
            Piece::Memory { start, end, .. } => (end - start) as u64,
            Piece::File { start, end, .. } => end - start,
        }
    }
    fn part(&self, from: u64, to: u64) -> Piece {
        let mut piece = self.clone();
        match &mut piece {
            Piece::Memory { start, end, .. } => {
                (*start, *end) = (*start + from as usize, *start + to as usize)
            }
            Piece::File { start, end, .. } => (*start, *end) = (*start + from, *start + to),
        }
        piece
    }
}

struct Blob(Vec<Piece>);
impl NativeData for Blob {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

struct Classes {
    blob: Object,
    reader: Object,
}
impl NativeData for Classes {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.blob.into(), self.reader.into()]);
    }
}

fn classes(rt: &mut Runtime) -> (Object, Object) {
    if let Some(classes) = rt.extension::<Classes>() {
        return (classes.blob, classes.reader);
    }
    let illegal: NativeFn = |rt, _| crate::support::illegal(rt);
    let blob = class(
        rt,
        "Blob",
        None,
        illegal,
        &[("getReader", get_reader), ("slice", slice)],
    );
    let reader = class(rt, "BlobReader", None, illegal, &[("pull", pull)]);
    rt.set_extension(Classes { blob, reader });
    (blob, reader)
}

fn new(rt: &mut Runtime, pieces: Vec<Piece>) -> Object {
    let (class, _) = classes(rt);
    let proto = crate::support::prototype_of(rt, class);
    rt.new_native(Some(proto), Blob(pieces))
}
fn blob(rt: &mut Runtime, value: Value) -> Result<Data<Blob>> {
    match value.as_object().and_then(|o| o.data::<Blob>()) {
        Some(blob) => Ok(blob),
        None => rt.throw_type("argument must be a Blob"),
    }
}

/// (from, to)
fn slice(rt: &mut Runtime, args: &Args) -> Result {
    let pieces = blob(rt, args.this)?.0.clone();
    let (from, to) = (number_arg(args, 0) as u64, number_arg(args, 1) as u64);
    let mut out = Vec::new();
    let mut at = 0;
    for piece in &pieces {
        let (start, end) = (from.max(at), to.min(at + piece.len()));
        if start < end {
            out.push(piece.part(start - at, end - at));
        }
        at += piece.len();
    }
    Ok(new(rt, out).into())
}

// ---------------------------------------------------------------------------
// Reading

struct Reader {
    pieces: Vec<Piece>,
    /// Which piece is next, and how much of it was read.
    at: (usize, u64),
}
impl NativeData for Reader {
    const KIND: Kind = Kind::Native;
    fn trace(&self, _: &mut Marker) {}
}

fn get_reader(rt: &mut Runtime, args: &Args) -> Result {
    let pieces = blob(rt, args.this)?.0.clone();
    let (_, class) = classes(rt);
    let proto = crate::support::prototype_of(rt, class);
    Ok(rt
        .new_native(Some(proto), Reader { pieces, at: (0, 0) })
        .into())
}

const CHUNK: u64 = 64 << 10;

/// `pull(callback)`: calls it with (status, buffer, last): 1 and a buffer, 0 at
/// the end, or a negative status for an error.
fn pull(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut reader) = args.this.as_object().and_then(|o| o.data::<Reader>()) else {
        return rt.throw_type("Illegal invocation");
    };
    let callback = args.get(0);
    let undefined = Value::UNDEFINED;
    let (index, offset) = reader.at;
    let Some(piece) = reader.pieces.get(index).cloned() else {
        rt.call(callback, undefined, &[Value::int(0), undefined, undefined])?;
        return Ok(Value::int(0));
    };
    match piece {
        Piece::Memory { bytes, start, end } => {
            reader.at = (index + 1, 0);
            let buffer = rt.new_array_buffer(&bytes[start..end])?;
            rt.call(
                callback,
                undefined,
                &[Value::int(1), buffer.into(), undefined],
            )?;
            Ok(Value::int(1))
        }
        Piece::File {
            path,
            start,
            end,
            modified,
            size,
        } => {
            let count = (end - start - offset).min(CHUNK);
            reader.at = if start + offset + count >= end {
                (index + 1, 0)
            } else {
                (index, offset + count)
            };
            let ids = crate::async_hooks::new_resource(
                rt,
                args.this.as_object().expect("a reader"),
                "BLOBREADER",
            );
            let held = rt.new_array_from(&[args.this, callback]);
            crate::pool::queue_work(
                rt,
                held.into(),
                move || read_file(&path, start + offset, count, modified, size),
                move |rt, held, read| {
                    let held = held.as_object().expect("made above");
                    let [reader, callback] = [0, 1].map(|i| held.dense(i).expect("two elements"));
                    let args = match read {
                        Ok(bytes) => [Value::int(1), rt.new_array_buffer(&bytes)?.into()],
                        Err(errno) => [errno.into(), Value::UNDEFINED],
                    };
                    let reader = reader.as_object().expect("a reader");
                    crate::async_hooks::call_back(rt, reader, callback, &args, ids);
                    Ok(())
                },
            );
            Ok(Value::int(1))
        }
    }
}

fn read_file(
    path: &[u8],
    at: u64,
    count: u64,
    modified: (i64, i64),
    size: u64,
) -> std::result::Result<Vec<u8>, i32> {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let file = std::fs::File::open(super::fs::as_path(path)).map_err(|e| crate::uv::from_io(&e))?;
    let info = file.metadata().map_err(|e| crate::uv::from_io(&e))?;
    // The blob is what the file was when it was made.
    if (info.mtime(), info.mtime_nsec()) != modified || info.len() != size {
        return Err(crate::uv::EINVAL);
    }
    let mut bytes = vec![0; count as usize];
    file.read_exact_at(&mut bytes, at)
        .map_err(|e| crate::uv::from_io(&e))?;
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// Messages and URLs

struct BlobPart(Vec<Piece>);
impl super::messaging::Part for BlobPart {
    fn receive(self: Box<Self>, rt: &mut Runtime) -> Result<Object> {
        Ok(new(rt, self.0))
    }
    fn copy(&self) -> Option<Box<dyn super::messaging::Part>> {
        Some(Box::new(BlobPart(self.0.clone())))
    }
}
pub fn to_part(o: Object) -> Option<Box<dyn super::messaging::Part>> {
    Some(Box::new(BlobPart(o.data::<Blob>()?.0.clone())))
}

struct Stored {
    pieces: Vec<Piece>,
    length: f64,
    kind: String,
}
/// What `URL.createObjectURL` made. All threads see it.
static STORE: Mutex<Option<HashMap<String, Stored>>> = Mutex::new(None);

pub static BINDING: Binding = Binding { name: "blob", init };

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            // (sources, length)
            ("createBlob", |rt, args| {
                let mut pieces = Vec::new();
                for &source in rt.list_from_array_like(args.get(0))?.iter() {
                    if let Some(blob) = source.as_object().and_then(|o| o.data::<Blob>()) {
                        pieces.extend(blob.0.iter().cloned());
                    } else if let Some(bytes) = slice_of(source) {
                        if !bytes.is_empty() {
                            let end = bytes.len();
                            pieces.push(Piece::Memory {
                                bytes: Arc::new(bytes.to_vec()),
                                start: 0,
                                end,
                            });
                        }
                    } else {
                        return rt.throw_type("a source must be a buffer or a Blob");
                    }
                }
                Ok(new(rt, pieces).into())
            }),
            // (id, blob, length, type)
            ("storeDataObject", |rt, args| {
                let id = string_arg(rt, args, 0)?;
                let pieces = blob(rt, args.get(1))?.0.clone();
                let (length, kind) = (number_arg(args, 2), string_arg(rt, args, 3)?);
                let mut store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
                store.get_or_insert_default().insert(
                    id,
                    Stored {
                        pieces,
                        length,
                        kind,
                    },
                );
                Ok(Value::UNDEFINED)
            }),
            ("getDataObject", |rt, args| {
                let id = string_arg(rt, args, 0)?;
                let found = {
                    let store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
                    store
                        .as_ref()
                        .and_then(|s| s.get(&id))
                        .map(|s| (s.pieces.clone(), s.length, s.kind.clone()))
                };
                let Some((pieces, length, kind)) = found else {
                    return Ok(Value::UNDEFINED);
                };
                let blob = new(rt, pieces);
                let kind = rt.string_value(&kind);
                Ok(rt
                    .new_array_from(&[blob.into(), length.into(), kind])
                    .into())
            }),
            ("revokeObjectURL", |rt, args| {
                let url = string_arg(rt, args, 0)?;
                // `blob:nodedata:<id>`
                if let Some(id) = url.strip_prefix("blob:nodedata:") {
                    let mut store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
                    store.get_or_insert_default().remove(id);
                }
                Ok(Value::UNDEFINED)
            }),
            ("concat", |rt, args| {
                let mut bytes = Vec::new();
                for &part in rt.list_from_array_like(args.get(0))?.iter() {
                    bytes.extend_from_slice(slice_of(part).map_or(&[], |b| b));
                }
                Ok(rt.new_array_buffer(&bytes)?.into())
            }),
            ("createBlobFromFilePath", |rt, args| {
                use std::os::unix::fs::MetadataExt;
                let path = crate::support::bytes_arg(rt, args.get(0))?;
                let Ok(info) = std::fs::metadata(super::fs::as_path(&path)) else {
                    return Ok(Value::UNDEFINED);
                };
                if info.is_dir() {
                    return throw_plain(rt, "a directory cannot be a Blob");
                }
                let size = info.len();
                let modified = (info.mtime(), info.mtime_nsec());
                let piece = Piece::File {
                    path: Arc::new(path),
                    start: 0,
                    end: size,
                    modified,
                    size,
                };
                let blob = new(rt, vec![piece]);
                Ok(rt
                    .new_array_from(&[blob.into(), Value::number(size as f64)])
                    .into())
            }),
        ],
    );
    Ok(())
}
