//! `v8`: numbers about the engine under the names V8 has for
//! them. Where Opon has no such thing the answer is 0.

use crate::support::{
    Binding, Shared, class, methods, not_implemented, set, set_number, string_arg,
};
use opon_vm::Value;
use opon_vm::cell::Kind;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::string::Text;

struct Buffers {
    heap: Shared<f64>,
    code: Shared<f64>,
    space: Shared<f64>,
}
impl NativeData for Buffers {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.heap.array, self.code.array, self.space.array]);
    }
}

const HEAP: [&str; 14] = [
    "kTotalHeapSizeIndex",
    "kTotalHeapSizeExecutableIndex",
    "kTotalPhysicalSizeIndex",
    "kTotalAvailableSize",
    "kUsedHeapSizeIndex",
    "kHeapSizeLimitIndex",
    "kMallocedMemoryIndex",
    "kPeakMallocedMemoryIndex",
    "kDoesZapGarbageIndex",
    "kNumberOfNativeContextsIndex",
    "kNumberOfDetachedContextsIndex",
    "kTotalGlobalHandlesSizeIndex",
    "kUsedGlobalHandlesSizeIndex",
    "kExternalMemoryIndex",
];
const CODE: [&str; 4] = [
    "kCodeAndMetadataSizeIndex",
    "kBytecodeAndMetadataSizeIndex",
    "kExternalScriptSourceSizeIndex",
    "kCPUProfilerMetaDataSizeIndex",
];
const SPACE: [&str; 4] = [
    "kSpaceSizeIndex",
    "kSpaceUsedSizeIndex",
    "kSpaceAvailableSizeIndex",
    "kPhysicalSpaceSizeIndex",
];
/// What the heap may grow to, if nobody has said: as V8 on such a machine.
pub const LIMIT: f64 = 4345298944.0;

pub static BINDING: Binding = Binding {
    name: "v8",
    init: |rt, target| {
        let buffers = Buffers {
            heap: Shared::float64(rt, 14),
            code: Shared::float64(rt, 4),
            space: Shared::float64(rt, 4),
        };
        for (name, array) in [
            ("heapStatisticsBuffer", buffers.heap.array),
            ("heapCodeStatisticsBuffer", buffers.code.array),
            ("heapSpaceStatisticsBuffer", buffers.space.array),
        ] {
            set(rt, target, name, array);
        }
        rt.set_extension(buffers);
        for names in [&HEAP[..], &CODE, &SPACE] {
            for (i, name) in names.iter().enumerate() {
                set_number(rt, target, name, i as f64);
            }
        }
        let spaces = rt.new_array();
        for name in crate::tables::HEAP_SPACES {
            let name = rt.string_value(name);
            crate::support::push(rt, spaces, name);
        }
        set(rt, target, "kHeapSpaces", spaces.into());
        let level = rt.new_object();
        set_number(rt, level, "DETAILED", 1.0);
        set_number(rt, level, "BRIEF", 0.0);
        set(rt, target, "detailLevel", level.into());
        methods(
            rt,
            target,
            &[
                ("cachedDataVersionTag", |_, _| {
                    Ok(Value::number(1_149_201_710.0))
                }),
                ("setHeapSnapshotNearHeapLimit", |_, _| Ok(Value::UNDEFINED)),
                ("updateHeapStatisticsBuffer", |rt, _| {
                    let usage = rt.memory_usage();
                    let buffers = rt.extension::<Buffers>().expect("made with the binding");
                    let limit = if usage.limit == usize::MAX {
                        LIMIT
                    } else {
                        usage.limit as f64
                    };
                    let used = usage.used as f64;
                    let values = [
                        used,
                        0.0,
                        used,
                        limit - used,
                        used,
                        limit,
                        used,
                        used,
                        0.0,
                        1.0,
                        0.0,
                        usage.handles as f64 * 16.0,
                        usage.handles as f64 * 16.0,
                        0.0,
                    ];
                    values
                        .iter()
                        .enumerate()
                        .for_each(|(i, &v)| buffers.heap.set(i, v));
                    Ok(Value::UNDEFINED)
                }),
                ("updateHeapCodeStatisticsBuffer", |rt, _| {
                    let code = rt.memory_usage().code as f64;
                    rt.extension::<Buffers>()
                        .expect("made with the binding")
                        .code
                        .set(1, code);
                    Ok(Value::UNDEFINED)
                }),
                // There is one space, which is where V8 has its old objects.
                ("updateHeapSpaceStatisticsBuffer", |rt, args| {
                    let is_old = crate::support::int_arg(args, 0) == 2;
                    let used = if is_old { rt.memory_used() as f64 } else { 0.0 };
                    let buffers = rt.extension::<Buffers>().expect("made with the binding");
                    [used, used, 0.0, used]
                        .iter()
                        .enumerate()
                        .for_each(|(i, &v)| buffers.space.set(i, v));
                    Ok(Value::UNDEFINED)
                }),
                // V8's options mean nothing here but for these.
                ("setFlagsFromString", |rt, args| {
                    let flag = string_arg(rt, args, 0)?;
                    if flag.trim_start_matches('-').replace('_', "-") == "expose-gc" {
                        crate::bootstrap::expose_gc(rt);
                    }
                    Ok(Value::UNDEFINED)
                }),
                ("isStringOneByteRepresentation", |rt, args| {
                    let s = rt.to_string(args.get(0))?;
                    Ok(matches!(s.text(), Text::Latin1(_)).into())
                }),
                ("getHashSeed", |rt, _| Ok(opon_vm::bigint::from_u64(rt, 0))),
            ],
        );
        let construct: NativeFn = |rt, args| {
            let proto = crate::support::new_target_prototype(rt, args)?;
            Ok(rt.new_object_with_proto(Some(proto)).into())
        };
        let class = class(
            rt,
            "GCProfiler",
            None,
            construct,
            &[
                ("start", |_, _| Ok(Value::UNDEFINED)),
                ("stop", |rt, _| not_implemented(rt, "v8.GCProfiler")),
            ],
        );
        set(rt, target, "GCProfiler", class.into());
        Ok(())
    },
};
