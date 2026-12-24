//! Class instances as the engine sees them.

use super::{ClassKind, JsCell, JsClass, Mutability, PropertyDescriptor, Tracer};
use crate::{Atom, Result, Value, function::Params, result::callback};
use core::any::TypeId;
use core::ptr::NonNull;
use opon_vm::{
    self as vm, List, PropertyKey,
    host::{ExoticOps, HostHeader, HostVTable, host_of, host_of_callee},
    props::Descriptor,
};

/// The boxed data of an instance.
#[repr(C)]
pub(crate) struct ClassCell<'js, C: JsClass<'js>> {
    header: HostHeader,
    pub(crate) data: JsCell<'js, C>,
}

impl<'js, C: JsClass<'js>> ClassCell<'js, C> {
    const VTABLE: &'static HostVTable = &HostVTable {
        type_id: TypeId::of::<C::Changed<'static>>,
        trace: Some(Self::trace),
        drop: Self::drop_box,
        in_use: Self::in_use,
        exotic: if matches!(C::KIND, ClassKind::Exotic) {
            Some(Self::EXOTIC)
        } else {
            None
        },
        size: size_of::<Self>(),
    };
    const EXOTIC: &'static ExoticOps = &ExoticOps {
        define: None,
        get_own: get_own::<C>,
        has: has::<C>,
        get: get::<C>,
        set: set::<C>,
        delete: delete::<C>,
        keys: keys::<C>,
    };

    pub(super) fn into_host(value: C) -> NonNull<HostHeader> {
        let this = ClassCell {
            header: HostHeader::new(Self::VTABLE),
            data: JsCell::new(value),
        };
        NonNull::from(Box::leak(Box::new(this))).cast()
    }

    pub(super) fn header(&self) -> &HostHeader {
        &self.header
    }

    unsafe fn trace(this: NonNull<HostHeader>, tracer: &mut vm::host::Tracer) {
        // SAFETY: the vtable belongs to this type.
        let this = unsafe { this.cast::<Self>().as_ref() };
        // What cannot be looked at counts as held from outside.
        if let Ok(data) = this.data.try_borrow() {
            data.trace(Tracer::new(tracer));
        }
    }
    unsafe fn drop_box(this: NonNull<HostHeader>) {
        // SAFETY: made by `into_host`.
        drop(unsafe { Box::from_raw(this.cast::<Self>().as_ptr()) });
    }
    unsafe fn in_use(this: NonNull<HostHeader>) -> bool {
        // SAFETY: the vtable belongs to this type.
        <C::Mutable as Mutability>::is_borrowed(&unsafe { this.cast::<Self>().as_ref() }.data.cell)
    }
}

/// The data of an object, if it is a `C`.
#[inline]
pub(super) fn class_host<'js, C: JsClass<'js>>(
    o: vm::Object,
) -> Option<NonNull<ClassCell<'js, C>>> {
    let host = host_of(o)?;
    // SAFETY: the data of a living object is alive.
    let vtable = unsafe { host.as_ref() }.vtable;
    // Usually there is one vtable for a type, and comparing ids takes a call.
    let is_same = core::ptr::eq(vtable, ClassCell::<C>::VTABLE)
        || (vtable.type_id)() == TypeId::of::<C::Changed<'static>>();
    is_same.then(|| host.cast())
}

/// Calls an instance of a callable class.
pub(super) fn call<'js, C: JsClass<'js>>(rt: &mut vm::Runtime, args: &vm::Args) -> vm::Result {
    let Some(host) = host_of_callee(args) else {
        return rt.throw_type("The object cannot be called: its runtime is ending");
    };
    let result = callback(rt, |ctx| {
        // SAFETY: functions with this native function are instances of `C`.
        // The callee is alive during the call.
        let this = unsafe { host.cast::<ClassCell<'js, C>>().as_ref() };
        Ok(C::call(&this.data, Params::new(ctx.clone(), args))?.into_js_value())
    });
    vm::heap::keep_alive(args.callee);
    crate::function::checked(rt, args, result)
}

/// Calls one of the hooks of an exotic class.
#[inline]
fn hook<'js, C: JsClass<'js>, R>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    f: impl FnOnce(&JsCell<'js, C>, &crate::Ctx<'js>) -> Result<R>,
) -> vm::Result<R> {
    let Some(host) = class_host::<C>(o) else {
        return rt.throw_type("The object cannot be used: its runtime is ending");
    };
    // SAFETY: the data is alive while the object is.
    let result = callback(rt, |ctx| f(unsafe { &host.as_ref().data }, ctx));
    vm::heap::keep_alive(o);
    result
}

fn get_own<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    key: PropertyKey,
) -> vm::Result<Option<Descriptor>> {
    hook::<C, _>(rt, o, |this, ctx| {
        let found = C::exotic_get_own_property(this, ctx, Atom::from_key(ctx.clone(), key))?;
        Ok(found.map(|p| raw_descriptor(&p)))
    })
}

fn raw_descriptor(p: &PropertyDescriptor) -> Descriptor {
    let mut descriptor = Descriptor {
        enumerable: Some(p.enumerable),
        configurable: Some(p.configurable),
        ..Descriptor::default()
    };
    if p.is_getset {
        descriptor.get = Some(p.getter.as_js_value());
        descriptor.set = Some(p.setter.as_js_value());
    } else {
        descriptor.value = Some(p.value.as_js_value());
        descriptor.writable = Some(p.writable);
    }
    descriptor
}

fn has<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    key: PropertyKey,
) -> vm::Result<bool> {
    hook::<C, _>(rt, o, |this, ctx| {
        C::exotic_has_property(this, ctx, Atom::from_key(ctx.clone(), key))
    })
}

fn get<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    key: PropertyKey,
    receiver: vm::Value,
) -> vm::Result {
    hook::<C, _>(rt, o, |this, ctx| {
        let atom = Atom::from_key(ctx.clone(), key);
        let receiver = Value::from_js_value(ctx.clone(), receiver);
        Ok(C::exotic_get_property(this, ctx, atom, receiver)?.into_js_value())
    })
}

fn set<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    key: PropertyKey,
    value: vm::Value,
    receiver: vm::Value,
) -> vm::Result<bool> {
    hook::<C, _>(rt, o, |this, ctx| {
        let atom = Atom::from_key(ctx.clone(), key);
        let receiver = Value::from_js_value(ctx.clone(), receiver);
        let value = Value::from_js_value(ctx.clone(), value);
        C::exotic_set_property(this, ctx, atom, receiver, value)
    })
}

fn delete<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    key: PropertyKey,
) -> vm::Result<bool> {
    hook::<C, _>(rt, o, |this, ctx| {
        C::exotic_delete_property(this, ctx, Atom::from_key(ctx.clone(), key))
    })
}

fn keys<'js, C: JsClass<'js>>(
    rt: &mut vm::Runtime,
    o: vm::Object,
    out: &mut List,
    only_enumerable: bool,
) -> vm::Result<()> {
    hook::<C, _>(rt, o, |this, ctx| {
        for name in C::exotic_get_own_property_names(this, ctx)? {
            if name.is_enumerable || !only_enumerable {
                let key = name.atom.key().to_value(ctx.rt());
                out.push(ctx.rt(), key);
            }
        }
        Ok(())
    })
}
