//! Property and variable access with inline caches: the slow halves, which do
//! the access in full and teach the cache.

use crate::cell::{Kind, flag};
use crate::code::{Ic, IcKind, ScopeInfo};
use crate::convert::to_boolean;
use crate::object::{Internal, OBJECT_HEADER, Object, SLOTS_DATA};
use crate::props::Descriptor;
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::scope::Scope;
use crate::shape::{SHAPE_NUMBER, SHAPE_STRING, Shape, attr};
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::unit::BindingKind;

/// Refills after which a site is left alone: it sees too many shapes.
pub(crate) const MAX_MISSES: u8 = 64;

/// Whether named properties of objects of this kind are only in their slots.
pub(crate) fn is_cacheable(rt: &Runtime, o: Object, key: PropertyKey) -> bool {
    match o.kind() {
        Kind::Proxy | Kind::CallableProxy | Kind::ModuleNamespace => false,
        // Whatever the object: another with the same shape may be a typed
        // array, for which these names are special.
        _ if crate::typed_array::is_numeric_name(key) => false,
        Kind::Array | Kind::StringObject => key != rt.names.length,
        Kind::Native if o.has_flag(flag::EXOTIC) => false,
        // See `Runtime::activation_of`.
        _ if key == rt.names.caller || key == rt.names.arguments => o
            .shape(rt)
            .lookup(key)
            .is_none_or(|(_, attrs)| attrs & attr::ACCESSOR == 0),
        _ => true,
    }
}

/// Where a slot is, as an inline cache says it.
pub fn place(shape: Shape, slot: usize) -> (bool, u32) {
    let cap = shape.inline_cap();
    if slot < cap {
        (true, (OBJECT_HEADER + slot * 8) as u32)
    } else {
        (false, (SLOTS_DATA + (slot - cap) * 8) as u32)
    }
}

/// # Safety
/// The cache matched `o`, so the offset is one of its slots.
#[inline(always)]
pub(crate) unsafe fn slot_at(o: *const u8, offset: u32) -> *mut Value {
    // SAFETY: by the contract.
    unsafe { o.add(offset as usize) as *mut Value }
}
/// # Safety
/// As `slot_at`, for a slot outside the object.
#[inline(always)]
pub(crate) unsafe fn far_slot_at(o: *const u8, offset: u32) -> *mut Value {
    // SAFETY: by the contract; `slots` is the first field after the header.
    unsafe { (*(o.add(8) as *const *const u8)).add(offset as usize) as *mut Value }
}

/// The value of a property at the place that an entry for the object's shape
/// says.
#[inline(always)]
fn read_entry(o: Object, entry: &crate::shared::Entry) -> Option<Value> {
    use crate::shared::how;
    let base = if entry.holder == 0 {
        o.addr()
    } else {
        entry.holder
    } as *const u8;
    // SAFETY: the shape, and the epoch for a prototype, prove the place.
    if entry.how <= how::FAR {
        // Which of the two it is changes from one object to the next: no jump.
        const { assert!(how::INLINE == 0 && how::FAR == 1) };
        // Every object has the pointer; what it is only counts if it is needed.
        let far = unsafe { *(base.add(8) as *const usize) };
        let mask = (entry.how as usize).wrapping_neg();
        let base = base as usize;
        let at = (base ^ (base ^ far) & mask) + entry.offset as usize;
        return Some(unsafe { *(at as *const Value) });
    }
    match entry.how {
        how::ABSENT => Some(Value::UNDEFINED),
        how::ARRAY_LENGTH => Some(o.array_length().into()),
        _ => None,
    }
}

/// Reads a property of an object or string by way of the table for all code,
/// `EMPTY` if that does not know it. Apart from its caller, for whose registers
/// it does nothing.
#[inline(never)]
fn read_shared(table: &crate::shared::Shared, cell: Value, key: PropertyKey, epoch: u32) -> Value {
    // SAFETY: every cell starts with its shape. Only objects and strings have
    // one that is in the table.
    let (shape, o) = unsafe { (*(cell.0 as *const u32), Object::from_cell(cell.0)) };
    match table.find(shape, key.0, epoch) {
        Some(entry) => read_entry(o, entry).unwrap_or(Value::EMPTY),
        None => Value::EMPTY,
    }
}

/// Writes a property at the place that an entry for writing says.
#[inline(always)]
fn write_entry(o: Object, entry: &crate::shared::Entry, value: Value) {
    use crate::shared::how;
    let at = o.addr() as *const u8;
    // SAFETY: the shape proves the offset.
    unsafe {
        match entry.how {
            how::INLINE => *slot_at(at, entry.offset) = value,
            how::FAR => *far_slot_at(at, entry.offset) = value,
            _ => {
                o.set_shape_id(entry.holder as u32);
                *slot_at(at, entry.offset) = value;
            }
        }
    }
}

impl Runtime {
    /// Reads a named property if a cache knows where it is. This cannot fail and
    /// runs nothing.
    #[inline(always)]
    pub(crate) fn get_named_quick(&self, value: Value, ic: *const Ic) -> Option<Value> {
        // SAFETY: the cache belongs to running code. A matching shape proves
        // that the cached offset is good for this cell.
        unsafe {
            if value.is_cell() && *(value.0 as *const u32) == (*ic).shape {
                let o = value.0 as *const u8;
                match (*ic).kind {
                    IcKind::Inline => return Some(*slot_at(o, (*ic).offset)),
                    IcKind::Slots => return Some(*far_slot_at(o, (*ic).offset)),
                    IcKind::HolderInline if (*ic).epoch == self.proto_epoch => {
                        return Some(*slot_at((*ic).holder.0 as *const u8, (*ic).offset));
                    }
                    IcKind::HolderSlots if (*ic).epoch == self.proto_epoch => {
                        return Some(*far_slot_at((*ic).holder.0 as *const u8, (*ic).offset));
                    }
                    // Optional properties are read all the time.
                    IcKind::Absent if (*ic).epoch == self.proto_epoch => {
                        return Some(Value::UNDEFINED);
                    }
                    _ => {}
                }
            }
        }
        // Places that have missed often are asked for first: they are the ones that
        // get here again and again.
        // SAFETY: as above.
        if unsafe { (*ic).misses } >= MAX_MISSES && value.is_cell() {
            let found = read_shared(&self.shared, value, unsafe { (*ic).key }, self.proto_epoch);
            if !found.is_empty() {
                return Some(found);
            }
        }
        // SAFETY: as above. Here `new_shape` is the shape that the prototype of
        // numbers had, which proves the place.
        unsafe {
            if value.is_number()
                && (*ic).shape == SHAPE_NUMBER
                && *((*ic).holder.0 as *const u32) == (*ic).new_shape
            {
                let holder = (*ic).holder.0 as *const u8;
                return Some(match (*ic).kind {
                    IcKind::HolderInline => *slot_at(holder, (*ic).offset),
                    _ => *far_slot_at(holder, (*ic).offset),
                });
            }
        }
        // SAFETY: as above.
        if value.is_string()
            && unsafe { (*ic).key } == self.names.length
            && !(self.shared.is_on() && self.takes_notes())
        {
            return Some(Value::int(value.as_string().unwrap().len() as i32));
        }
        None
    }

    /// Reads a named property through its cache.
    #[inline(always)]
    pub(crate) fn get_named(&mut self, value: Value, ic: *mut Ic) -> Result {
        match self.get_named_quick(value, ic) {
            Some(value) => Ok(value),
            None => self.get_named_slow(value, ic),
        }
    }

    #[inline(never)]
    pub(crate) fn get_named_slow(&mut self, value: Value, ic: *mut Ic) -> Result {
        // SAFETY: the cache belongs to code that is running. Nothing below keeps
        // the borrow across something that changes it.
        let cached = unsafe { &*ic };
        let key = cached.key;
        if key == self.names.length
            && let Some(s) = value.as_string()
        {
            // For machine code, which asks the table.
            self.shared.learn_string_length(key);
            return Ok(s.len().into());
        }
        if cached.misses >= MAX_MISSES
            && value.is_cell()
            && self.shared.is_wanted()
            // SAFETY: every cell starts with its shape.
            && let shape = unsafe { *(value.0 as *const u32) }
            && let Some(entry) = self.shared.find(shape, key.0, self.proto_epoch)
            // SAFETY: objects and strings are the cells whose shape is there.
            && let Some(value) = read_entry(unsafe { Object::from_cell(value.0) }, entry)
        {
            return Ok(value);
        }
        if let Some(o) = value.as_object()
            && o.kind() == Kind::Proxy
        {
            return crate::proxy::get(self, o, key, value);
        }
        // Methods of numbers and booleans, which have no shape to go by.
        if !value.is_cell() && !value.is_nullish() {
            let proto = self.prototype_of_primitive(value);
            if value.is_number() && !self.takes_notes() {
                self.learn_number_method(proto, ic, key);
            }
            return match self.get_known(proto, key) {
                Some(value) => Ok(value),
                None => self.get_v(value, key),
            };
        }
        // Nor do these keep one, and most of what symbols have are getters.
        if value.is_symbol() || value.is_bigint() {
            return self.get_v(value, key);
        }
        if value.is_cell()
            // SAFETY: every cell starts with its shape.
            && unsafe { *(value.0 as *const u32) } == cached.shape
        {
            match cached.kind {
                IcKind::ArrayLength => {
                    let o = value.as_object().expect("an array");
                    return Ok(o.array_length().into());
                }
                IcKind::Absent if cached.epoch == self.proto_epoch => return Ok(Value::UNDEFINED),
                IcKind::Getter if cached.epoch == self.proto_epoch => {
                    let holder = cached.holder.as_object().expect("a prototype");
                    let accessor = holder.slot(holder.shape(self), cached.offset as usize);
                    // SAFETY: the cache was filled from an accessor property.
                    let accessor = unsafe { crate::object::Accessor::from_slot(accessor) };
                    // Loops over typed arrays read `length` all the time.
                    if let Some(o) = value.as_object()
                        && o.kind() == Kind::TypedArray
                        && accessor.get() == self.intrinsic(Intrinsic::TypedArrayLength).into()
                    {
                        return Ok(crate::typed_array::length(o).unwrap_or(0).into());
                    }
                    return self.call_getter(accessor, value);
                }
                _ => {}
            }
        }
        if value.is_cell()
            // SAFETY: every cell starts with its shape, and a match proves the
            // offset.
            && let Some(other) = cached.other(unsafe { *(value.0 as *const u32) })
        {
            let o = value.0 as *const u8;
            let holder = other.holder.0 as *const u8;
            let current = other.epoch == self.proto_epoch;
            // SAFETY: as above.
            unsafe {
                match other.kind {
                    IcKind::Inline => return Ok(*slot_at(o, other.offset)),
                    IcKind::Slots => return Ok(*far_slot_at(o, other.offset)),
                    IcKind::HolderInline if current => return Ok(*slot_at(holder, other.offset)),
                    IcKind::HolderSlots if current => {
                        return Ok(*far_slot_at(holder, other.offset));
                    }
                    IcKind::Absent if current => return Ok(Value::UNDEFINED),
                    _ => {}
                }
            }
        }
        if cached.misses < MAX_MISSES || self.shared.is_on() {
            self.learn_get(value, ic, key);
            // Says that this has run, even if there is nothing to learn.
            // SAFETY: as above.
            unsafe { (*ic).misses = (*ic).misses.max(1) };
        }
        self.get_v(value, key)
    }

    /// Lets a cache remember a property of the prototype of numbers. Without a
    /// compiler only: that takes a shape in a cache for one that objects have.
    fn learn_number_method(&mut self, proto: Object, ic: *mut Ic, key: PropertyKey) {
        let shape = proto.shape(self);
        if let Some((slot, attrs)) = shape.lookup(key)
            && attrs & attr::ACCESSOR == 0
            && proto.kind() != Kind::Proxy
        {
            let (inline, offset) = place(shape, slot);
            // SAFETY: the cache belongs to code that is running.
            unsafe {
                (*ic).shape = SHAPE_NUMBER;
                (*ic).kind = if inline {
                    IcKind::HolderInline
                } else {
                    IcKind::HolderSlots
                };
                (*ic).offset = offset;
                (*ic).holder = proto.into();
                (*ic).new_shape = shape.cache_id();
            }
        }
    }

    pub(crate) fn learn_get(&mut self, value: Value, ic: *mut Ic, key: PropertyKey) {
        if let Some((shape, kind, offset, holder)) = self.find_place(value, key) {
            self.fill(ic, shape, kind, offset, holder);
            self.shared
                .learn(shape, key.0, kind, offset, holder, self.proto_epoch);
        }
    }

    /// Where reading a property of `value` finds it, for a cache to keep: the
    /// shape this holds for, the sort of place, the offset, and the prototype.
    fn find_place(&mut self, value: Value, key: PropertyKey) -> Option<(u32, IcKind, u32, Value)> {
        if key == self.names.length && value.is_string() {
            return None;
        }
        let (id, start) = if let Some(o) = value.as_object() {
            if o.is_array_kind() && key == self.names.length {
                let id = o.shape(self).cache_id();
                return Some((id, IcKind::ArrayLength, 0, Value::EMPTY));
            }
            if o.has_flag(flag::LAZY_FUNCTION)
                && (key == self.names.prototype
                    || key == self.names.name
                    || key == self.names.length)
            {
                self.materialize_function(o);
            }
            (None, o)
        } else if value.is_string() {
            let proto = self.prototype_of_primitive(value);
            self.mark_string_prototype(proto);
            (Some(SHAPE_STRING), proto)
        } else {
            return None;
        };
        let receiver_id = |rt: &Runtime| id.unwrap_or_else(|| start.shape(rt).cache_id());
        let mut o = start;
        loop {
            if !is_cacheable(self, o, key) {
                return None;
            }
            self.make_lazy_property(o, key);
            let shape = o.shape(self);
            if let Some((slot, attrs)) = shape.lookup(key) {
                let own = id.is_none() && o == start;
                let (inline, offset) = place(shape, slot);
                if attrs & attr::ACCESSOR != 0 {
                    // An accessor of the receiver itself differs between
                    // objects of one shape.
                    return (!own)
                        .then(|| (receiver_id(self), IcKind::Getter, slot as u32, o.into()));
                }
                let kind = match (own, inline) {
                    (true, true) => IcKind::Inline,
                    (true, false) => IcKind::Slots,
                    (false, true) => IcKind::HolderInline,
                    (false, false) => IcKind::HolderSlots,
                };
                return Some((receiver_id(self), kind, offset, o.into()));
            }
            // A lazy function's missing properties count too.
            if o != start && o.has_flag(flag::LAZY_FUNCTION) {
                self.materialize_function(o);
                if o.shape(self).lookup(key).is_some() {
                    continue;
                }
            }
            match shape.proto() {
                Some(proto) => o = proto,
                None => {
                    return Some((receiver_id(self), IcKind::Absent, 0, Value::EMPTY));
                }
            }
        }
    }

    /// `ic` is null if there is none.
    fn fill(&mut self, ic: *mut Ic, shape: u32, kind: IcKind, offset: u32, holder: Value) {
        if ic.is_null() {
            return;
        }
        // SAFETY: the cache belongs to code that is running.
        unsafe {
            if (*ic).misses >= MAX_MISSES {
                return;
            }
            if !(*ic).remember(shape) {
                // Many shapes in turn: soon it is not worth learning more.
                (*ic).misses = (*ic).misses.saturating_add(7);
            }
            (*ic).shape = shape;
            (*ic).kind = kind;
            (*ic).offset = offset;
            (*ic).epoch = self.proto_epoch;
            (*ic).holder = holder;
            (*ic).misses = (*ic).misses.saturating_add(1);
        }
    }

    /// `fill` for adding a property, after which objects have the shape `after`.
    fn fill_addition(
        &mut self,
        ic: *mut Ic,
        shape: u32,
        kind: IcKind,
        offset: u32,
        holder: Value,
        after: Shape,
    ) {
        // SAFETY: the cache belongs to code that is running. One that is full
        // stays as it is, all of it.
        unsafe {
            if !ic.is_null() && (*ic).misses < MAX_MISSES {
                self.fill(ic, shape, kind, offset, holder);
                (*ic).new_shape = after.cache_id();
            }
        }
    }

    // --- Writing --------------------------------------------------------------------

    /// Assigns a named property if its cache knows how. As `get_named_quick`.
    #[inline(always)]
    pub(crate) fn put_named_quick(&self, target: Value, value: Value, ic: *const Ic) -> bool {
        // SAFETY: as `get_named`.
        unsafe {
            if target.is_cell() && *(target.0 as *const u32) == (*ic).shape {
                let o = target.0 as *mut u8;
                match (*ic).kind {
                    IcKind::Inline => {
                        *slot_at(o, (*ic).offset) = value;
                        return true;
                    }
                    IcKind::Slots => {
                        *far_slot_at(o, (*ic).offset) = value;
                        return true;
                    }
                    IcKind::AddInline if (*ic).epoch == self.proto_epoch => {
                        *(o as *mut u32) = (*ic).new_shape;
                        *slot_at(o, (*ic).offset) = value;
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Assigns a named property through its cache.
    #[inline(always)]
    pub(crate) fn put_named(
        &mut self,
        target: Value,
        value: Value,
        ic: *mut Ic,
        strict: bool,
    ) -> Result<()> {
        if self.put_named_quick(target, value, ic) {
            return Ok(());
        }
        self.put_named_slow(target, value, ic, strict)
    }

    #[inline(never)]
    pub(crate) fn put_named_slow(
        &mut self,
        target: Value,
        value: Value,
        ic: *mut Ic,
        strict: bool,
    ) -> Result<()> {
        // SAFETY: the cache belongs to code that is running. Nothing below keeps
        // the borrow across something that changes it.
        let cached = unsafe { &*ic };
        let key = cached.key;
        if let Some(o) = target.as_object() {
            if cached.misses >= MAX_MISSES
                && self.shared.is_wanted()
                && let Some(entry) =
                    (self.shared).find(o.shape_id(), key.0 | crate::shared::WRITE, self.proto_epoch)
            {
                write_entry(o, entry, value);
                return Ok(());
            }
            if o.shape_id() == cached.shape
                && cached.kind == IcKind::AddSlots
                && cached.epoch == self.proto_epoch
            {
                let shape = o.shape(self);
                // The collection this may cause must not free a shape that only
                // the cache knows, and may clear the cache.
                let (new_shape, offset) = (cached.new_shape, cached.offset);
                let after = self.shapes.get(new_shape);
                self.reserve_slots(o, shape.inline_cap(), shape.count() + 1);
                crate::heap::keep_alive(after);
                o.set_shape_id(new_shape);
                // SAFETY: room was made for the slot after the last.
                unsafe { *far_slot_at(o.addr() as *const u8, offset) = value };
                return Ok(());
            }
            if o.shape_id() == cached.shape
                && cached.kind == IcKind::Setter
                && cached.epoch == self.proto_epoch
            {
                let holder = cached.holder.as_object().expect("a prototype");
                let slot = holder.slot(holder.shape(self), cached.offset as usize);
                // SAFETY: the cache was filled from an accessor property.
                let setter = unsafe { crate::object::Accessor::from_slot(slot) }.set();
                if !setter.is_undefined() {
                    self.call(setter, target, &[value])?;
                    return Ok(());
                }
            }
            if let Some(other) = cached.other(o.shape_id()) {
                // SAFETY: the shape proves the offset.
                unsafe {
                    match other.kind {
                        IcKind::Inline => {
                            *slot_at(o.addr() as *const u8, other.offset) = value;
                            return Ok(());
                        }
                        IcKind::Slots => {
                            *far_slot_at(o.addr() as *const u8, other.offset) = value;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
            let learns = cached.misses < MAX_MISSES || self.shared.is_on();
            // SAFETY: as above. Says that this has run, whatever is learned.
            unsafe { (*ic).misses = (*ic).misses.max(1) };
            if learns && self.learn_put(o, value, ic, key) {
                return Ok(());
            }
            if self.set_with_receiver(o, key, value, target)? {
                return Ok(());
            }
            return if strict {
                self.throw_read_only(target, key)
            } else {
                Ok(())
            };
        }
        self.put_primitive(target, key, value, strict)
    }

    /// Assigns a property of a primitive, which only a setter can notice.
    fn put_primitive(
        &mut self,
        target: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> Result<()> {
        if target.is_nullish() {
            let what = if target.is_null() {
                "null"
            } else {
                "undefined"
            };
            let message = format!(
                "Cannot set properties of {what} (setting '{}')",
                key.display()
            );
            return self.throw_type(&message);
        }
        let proto = self.prototype_of_primitive(target);
        if !self.set_with_receiver(proto, key, value, target)? && strict {
            let message = format!(
                "Cannot create property '{}' on a primitive value",
                key.display()
            );
            return self.throw_type(&message);
        }
        Ok(())
    }

    /// Does the assignment and fills the cache if this is a simple case.
    fn learn_put(&mut self, o: Object, value: Value, ic: *mut Ic, key: PropertyKey) -> bool {
        // Prototypes must announce changes; leave them to the full path.
        if o.has_flag(flag::IS_PROTOTYPE | flag::LAZY_FUNCTION) || !is_cacheable(self, o, key) {
            return false;
        }
        let shape = o.shape(self);
        if let Some((slot, attrs)) = shape.lookup(key) {
            if attrs & (attr::ACCESSOR | attr::WRITABLE) != attr::WRITABLE {
                return false;
            }
            let (inline, offset) = place(shape, slot);
            let kind = if inline {
                IcKind::Inline
            } else {
                IcKind::Slots
            };
            // A prototype with this shape could be written through the cache;
            // that is fine, as cached reads load the value each time. Array
            // iteration is the exception, and its keys are not worth a cache.
            if key != self.names.next
                && key != PropertyKey::symbol(self.symbols.iterator)
                && (!ic.is_null() || shape.is_settled())
            {
                let id = shape.cache_id();
                self.fill(ic, id, kind, offset, Value::EMPTY);
                let key = key.0 | crate::shared::WRITE;
                self.shared.learn(id, key, kind, offset, Value::EMPTY, 0);
            }
            o.set_slot(shape, slot, value);
            return true;
        }
        if o.has_flag(flag::NON_EXTENSIBLE) {
            return false;
        }
        // The property is new, unless a prototype has something to say.
        let mut next = shape.proto();
        while let Some(p) = next {
            if !is_cacheable(self, p, key) || p.has_flag(flag::LAZY_FUNCTION) {
                return false;
            }
            let proto_shape = p.shape(self);
            if let Some((slot, attrs)) = proto_shape.lookup(key) {
                if attrs & attr::ACCESSOR != 0 {
                    // For the optimizer, which can build a setter in place.
                    let id = shape.cache_id();
                    self.fill(ic, id, IcKind::Setter, slot as u32, p.into());
                    return false;
                }
                if attrs & attr::WRITABLE == 0 {
                    return false;
                }
                break;
            }
            next = proto_shape.proto();
        }
        self.add_through_cache(o, shape, value, ic, key, true);
        true
    }

    fn add_through_cache(
        &mut self,
        o: Object,
        shape: Shape,
        value: Value,
        ic: *mut Ic,
        key: PropertyKey,
        assigns: bool,
    ) {
        self.add_slot(o, key, value, attr::ALL);
        let after = o.shape(self);
        if !shape.is_dictionary() && !after.is_dictionary() {
            let (inline, offset) = place(shape, shape.count());
            let kind = if inline {
                IcKind::AddInline
            } else {
                IcKind::AddSlots
            };
            let (id, new_shape) = (shape.cache_id(), after.cache_id());
            self.fill_addition(ic, id, kind, offset, Value::EMPTY, after);
            // A setter on a prototype is no matter for a definition.
            if inline && assigns {
                self.shared.insert(crate::shared::Entry {
                    key: key.0 | crate::shared::WRITE,
                    shape: id,
                    epoch: self.proto_epoch,
                    holder: new_shape as u64,
                    offset,
                    how: crate::shared::how::ADD,
                });
            }
        }
    }

    /// Defines a named property on a fresh object: literals and class fields.
    pub(crate) fn define_named(&mut self, target: Value, value: Value, ic: *mut Ic) -> Result<()> {
        // SAFETY: the cache belongs to code that is running.
        let (cached, key) = unsafe { (*ic, (*ic).key) };
        let o = target
            .as_object()
            .expect("literals and instances are objects");
        if o.shape_id() == cached.shape && cached.epoch == self.proto_epoch {
            if cached.kind == IcKind::AddInline {
                o.set_shape_id(cached.new_shape);
                // SAFETY: the cache matched.
                unsafe { *slot_at(o.addr() as *const u8, cached.offset) = value };
                return Ok(());
            }
            if cached.kind == IcKind::AddSlots {
                return self.put_named_slow(target, value, ic, true);
            }
            if matches!(cached.kind, IcKind::Inline | IcKind::Slots) {
                // SAFETY: the cache matched.
                unsafe {
                    match cached.kind {
                        IcKind::Inline => *slot_at(o.addr() as *const u8, cached.offset) = value,
                        _ => *far_slot_at(o.addr() as *const u8, cached.offset) = value,
                    }
                }
                return Ok(());
            }
        }
        let plain = !o.has_flag(
            flag::IS_PROTOTYPE | flag::LAZY_FUNCTION | flag::NON_EXTENSIBLE | flag::EXOTIC,
        );
        let shape = o.shape(self);
        if plain && shape.lookup(key).is_none() {
            self.add_through_cache(o, shape, value, ic, key, false);
            return Ok(());
        }
        if plain && let Some((slot, attr::ALL)) = shape.lookup(key) {
            // Such as one that `...` has put there: only the value changes.
            let (inline, offset) = place(shape, slot);
            let kind = if inline {
                IcKind::Inline
            } else {
                IcKind::Slots
            };
            self.fill(ic, shape.cache_id(), kind, offset, Value::EMPTY);
            o.set_slot(shape, slot, value);
            return Ok(());
        }
        self.create_data(o, key, value)
    }

    // --- Indexed access -----------------------------------------------------------------

    pub(crate) fn get_indexed(&mut self, target: Value, key: Value) -> Result {
        if let Some(o) = target.as_object() {
            if let Some(i) = key.as_index() {
                if let Some(value) = o.dense(i)
                    && (!o.has_flag(flag::EXOTIC) || o.is_array_kind())
                {
                    return Ok(value);
                }
                if o.kind() == Kind::TypedArray {
                    if let Some((ptr, element)) = crate::typed_array::element_ptr(o, i as usize) {
                        // SAFETY: `element_ptr` checked the range.
                        return Ok(unsafe { element.read(self, ptr) });
                    }
                    return Ok(Value::UNDEFINED);
                }
                if let Some(value) = self.own_element(o, i) {
                    return Ok(value);
                }
            }
            let key = self.to_property_key(key)?;
            if let Some(i) = key.as_index()
                && let Some(value) = self.own_element(o, i)
            {
                return Ok(value);
            }
            return self.get_keyed(o, key);
        }
        if let (Some(s), Some(i)) = (target.as_string(), key.as_index())
            && let Some(unit) = s.text().get(i as usize)
        {
            return Ok(self.char_string(unit).into());
        }
        if target.is_nullish() {
            // Reported without converting the key.
            let what = if target.is_null() {
                "null"
            } else {
                "undefined"
            };
            let key = self.describe(key);
            let message = format!("Cannot read properties of {what} (reading {key})");
            return self.throw_type(&message);
        }
        let key = self.to_property_key(key)?;
        self.get_v(target, key)
    }

    /// Reads an integer-keyed property of an ordinary object or array, when a
    /// look at the object itself is enough.
    #[inline]
    pub(crate) fn own_element(&self, o: Object, i: u32) -> Option<Value> {
        if o.has_flag(flag::EXOTIC) && !o.is_array_kind() {
            return None;
        }
        match o.element(i) {
            Some((value, attrs)) => (attrs & attr::ACCESSOR == 0).then_some(value),
            // Nobody else has one either.
            None => (!self.indexed_prototypes).then_some(Value::UNDEFINED),
        }
    }

    /// Assigns an integer-keyed property of an ordinary object or array when
    /// that is all there is to do.
    #[inline]
    fn put_own_element(&mut self, o: Object, i: u32, value: Value) -> bool {
        const REFUSES: u16 = flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY;
        let is_array = o.is_array_kind();
        if o.has_flag(REFUSES) || self.indexed_prototypes || o.has_flag(flag::EXOTIC) && !is_array {
            return false;
        }
        if let Some(map) = o.sparse()
            && map.get(i).is_some_and(|(_, attrs)| attrs != attr::ALL)
        {
            return false;
        }
        self.put_element(o, i, value, attr::ALL);
        if is_array && i >= o.array_length() {
            o.set_array_length(i + 1);
        }
        true
    }

    /// Reads a property whose name was computed.
    pub(crate) fn get_keyed(&mut self, o: Object, key: PropertyKey) -> Result {
        match self.get_known(o, key) {
            Some(value) => Ok(value),
            None => self.get(o, key),
        }
    }

    /// Reads a property whose place the table for all code knows, which needs
    /// no receiver. If it does not, it may the next time.
    #[inline]
    pub(crate) fn get_known(&mut self, o: Object, key: PropertyKey) -> Option<Value> {
        if key.is_index() || !self.shared.is_wanted() {
            return None;
        }
        if let Some(entry) = self.shared.find(o.shape_id(), key.0, self.proto_epoch)
            && let Some(value) = read_entry(o, entry)
        {
            return Some(value);
        }
        self.learn_known(o, key);
        None
    }
    #[inline(never)]
    fn learn_known(&mut self, o: Object, key: PropertyKey) {
        if o.shape(self).is_settled()
            && let Some((shape, kind, offset, holder)) = self.find_place(o.into(), key)
        {
            self.shared
                .learn(shape, key.0, kind, offset, holder, self.proto_epoch);
        }
    }

    /// Whether an object has a property, if its shape and those of its
    /// prototypes tell.
    pub(crate) fn learn_key(&mut self, o: Object, key: PropertyKey) -> Option<bool> {
        if o.has_flag(flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES) || !o.shape(self).is_settled() {
            return None;
        }
        let (shape, kind, offset, holder) = self.find_place(o.into(), key)?;
        self.shared
            .learn(shape, key.0, kind, offset, holder, self.proto_epoch);
        Some(kind != IcKind::Absent)
    }

    /// Assigns a named property of an object that is used as a table: a plain
    /// one that has its shape to itself. Its shape changes with every new key,
    /// so nothing is worth remembering.
    #[inline]
    fn put_in_table(&mut self, o: Object, key: PropertyKey, value: Value) -> bool {
        const SPECIAL: u16 = flag::EXOTIC
            | flag::IS_PROTOTYPE
            | flag::NON_EXTENSIBLE
            | flag::LAZY_FUNCTION
            | flag::LAZY_PROPERTIES;
        let shape = o.shape(self);
        if !shape.is_dictionary()
            || o.kind() != Kind::Object
            || o.has_flag(SPECIAL)
            || key.is_index()
        {
            return false;
        }
        if let Some((slot, attrs)) = shape.lookup(key) {
            let writable = attrs & (attr::ACCESSOR | attr::WRITABLE) == attr::WRITABLE;
            // One that is written again and again is worth it after all.
            if !writable || shape.is_settled() {
                return false;
            }
            o.set_slot(shape, slot, value);
            return true;
        }
        // Only a prototype may object to a new one.
        let mut next = shape.proto();
        while let Some(proto) = next {
            let shape = proto.shape(self);
            if proto.has_flag(flag::EXOTIC | flag::LAZY_FUNCTION | flag::LAZY_PROPERTIES)
                || shape.lookup(key).is_some()
            {
                return false;
            }
            next = shape.proto();
        }
        self.add_slot(o, key, value, attr::ALL);
        true
    }

    /// Assigns a property whose name was computed, if that is a simple case.
    fn put_keyed(&mut self, o: Object, key: PropertyKey, value: Value) -> bool {
        use crate::shared::WRITE;
        if key.is_index() || !self.shared.is_wanted() {
            return false;
        }
        if let Some(entry) = (self.shared).find(o.shape_id(), key.0 | WRITE, self.proto_epoch) {
            write_entry(o, entry, value);
            return true;
        }
        self.learn_put(o, value, std::ptr::null_mut(), key)
    }

    pub(crate) fn put_indexed(
        &mut self,
        target: Value,
        key: Value,
        value: Value,
        strict: bool,
    ) -> Result<()> {
        let Some(o) = target.as_object() else {
            if target.is_nullish() {
                let what = if target.is_null() {
                    "null"
                } else {
                    "undefined"
                };
                let key = self.describe(key);
                let message = format!("Cannot set properties of {what} (setting {key})");
                return self.throw_type(&message);
            }
            let key = self.to_property_key(key)?;
            return self.put_primitive(target, key, value, strict);
        };
        if let Some(i) = key.as_index() {
            if o.is_array_kind() && !o.is_sparse() {
                let plain = !o.has_flag(
                    flag::ELEMENTS_READONLY | flag::NON_EXTENSIBLE | flag::LENGTH_READONLY,
                );
                let len = o.elements().len();
                if plain && (i as usize) < len && !o.elements()[i as usize].is_empty() {
                    o.elements_mut()[i as usize] = value;
                    return Ok(());
                }
            } else if o.kind() == Kind::TypedArray && crate::typed_array::put_number(o, i, value) {
                return Ok(());
            }
            if self.put_own_element(o, i, value) {
                return Ok(());
            }
        }
        let key = self.to_property_key(key)?;
        if let Some(i) = key.as_index()
            && self.put_own_element(o, i, value)
        {
            return Ok(());
        }
        if self.put_in_table(o, key, value)
            || self.put_keyed(o, key, value)
            || self.set_with_receiver(o, key, value, target)?
            || !strict
        {
            return Ok(());
        }
        self.throw_read_only(target, key)
    }

    // --- Global variables -----------------------------------------------------------------

    /// Reads a global variable if its cache knows where it is. As
    /// `get_named_quick`.
    #[inline(always)]
    pub(crate) fn get_global_quick(&self, ic: *const Ic) -> Option<Value> {
        // SAFETY: the cache belongs to code that is running. The shape check
        // proves the offset.
        unsafe {
            let holder = (*ic).holder;
            if !holder.is_empty()
                && *(holder.0 as *const u32) == (*ic).shape
                && (*ic).epoch == self.proto_epoch
            {
                let value = match (*ic).kind {
                    IcKind::Inline => *slot_at(holder.0 as *const u8, (*ic).offset),
                    _ => *far_slot_at(holder.0 as *const u8, (*ic).offset),
                };
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
        None
    }

    /// Reads a global variable. `or_undefined` is for `typeof`.
    #[inline(always)]
    pub(crate) fn get_global(&mut self, ic: *mut Ic, or_undefined: bool) -> Result {
        match self.get_global_quick(ic) {
            Some(value) => Ok(value),
            None => self.get_global_slow(ic, or_undefined),
        }
    }

    #[inline(never)]
    pub(crate) fn get_global_slow(&mut self, ic: *mut Ic, or_undefined: bool) -> Result {
        // SAFETY: the cache belongs to code that is running.
        let key = unsafe { (*ic).key };
        let (lexicals, global) = (self.realm.lexicals, self.realm.global);
        for (o, is_lexical) in [(lexicals, true), (global, false)] {
            self.make_lazy_property(o, key);
            let shape = o.shape(self);
            let Some((slot, attrs)) = shape.lookup(key) else {
                continue;
            };
            if attrs & attr::ACCESSOR != 0 {
                break;
            }
            let value = o.slot(shape, slot);
            if is_lexical && value.is_empty() {
                let message = format!("Cannot access '{}' before initialization", key.display());
                return self.throw_reference(&message);
            }
            let (inline, offset) = place(shape, slot);
            let kind = if inline {
                IcKind::Inline
            } else {
                IcKind::Slots
            };
            self.fill(ic, shape.cache_id(), kind, offset, o.into());
            return Ok(value);
        }
        if self.has_property(global, key)? {
            return self.get(global, key);
        }
        if or_undefined {
            return Ok(Value::UNDEFINED);
        }
        self.throw_reference(&format!("{} is not defined", key.display()))
    }

    pub(crate) fn put_global(&mut self, value: Value, ic: *mut Ic, strict: bool) -> Result<()> {
        // SAFETY: the cache belongs to code that is running.
        let (cached, key) = unsafe { (*ic, (*ic).key) };
        // Kinds `Lexical` and `Slots` mean a writable, initialised variable.
        if let Some(holder) = cached.holder.as_object()
            && holder.shape_id() == cached.shape
            && cached.epoch == self.proto_epoch
        {
            // SAFETY: the shape check proves the offset.
            unsafe {
                match cached.kind {
                    IcKind::Inline => *slot_at(holder.addr() as *const u8, cached.offset) = value,
                    _ => *far_slot_at(holder.addr() as *const u8, cached.offset) = value,
                }
            }
            return Ok(());
        }
        let (lexicals, global) = (self.realm.lexicals, self.realm.global);
        for (o, is_lexical) in [(lexicals, true), (global, false)] {
            self.make_lazy_property(o, key);
            let shape = o.shape(self);
            let Some((slot, attrs)) = shape.lookup(key) else {
                continue;
            };
            if is_lexical {
                if o.slot(shape, slot).is_empty() {
                    let message =
                        format!("Cannot access '{}' before initialization", key.display());
                    return self.throw_reference(&message);
                }
                if attrs & attr::WRITABLE == 0 {
                    return self.throw_type("Assignment to constant variable.");
                }
            } else if attrs & (attr::ACCESSOR | attr::WRITABLE) != attr::WRITABLE {
                break;
            }
            o.set_slot(shape, slot, value);
            let (inline, offset) = place(shape, slot);
            let kind = if inline {
                IcKind::Inline
            } else {
                IcKind::Slots
            };
            self.fill(ic, shape.cache_id(), kind, offset, o.into());
            return Ok(());
        }
        if strict && !self.has_property(global, key)? {
            return self.throw_reference(&format!("{} is not defined", key.display()));
        }
        if !self.set_with_receiver(global, key, value, global.into())? && strict {
            return self.throw_read_only(global.into(), key);
        }
        Ok(())
    }

    pub(crate) fn init_global(&mut self, value: Value, key: PropertyKey) {
        let lexicals = self.realm.lexicals;
        let shape = lexicals.shape(self);
        let (slot, _) = shape.lookup(key).expect("declared when the script started");
        lexicals.set_slot(shape, slot, value);
    }

    // --- Variables found by name ------------------------------------------------------------

    /// Finds what holds a variable now, from `scope` outwards. The result is a
    /// scope or an object; undefined when nothing does.
    pub(crate) fn resolve_dynamic(&mut self, scope: Value, key: PropertyKey) -> Result {
        // SAFETY: scope registers hold scopes or null.
        let mut next = scope.is_cell().then(|| unsafe { Scope::from_value(scope) });
        while let Some(scope) = next {
            if scope.is_with() {
                let o = scope.get(0).as_object().expect("`with` holds an object");
                if self.has_property(o, key)? && !self.is_unscopable(o, key)? {
                    return Ok(o.into());
                }
            } else if let Some(info) = self.names_in_scope(scope) {
                if info.names.iter().any(|n| n.0 == key) {
                    return Ok(scope.to_value());
                }
                if let Some(added) = info.added
                    && self.ordinary_own_property(added, key).is_some()
                {
                    return Ok(added.into());
                }
            }
            next = scope.parent();
        }
        let (lexicals, global) = (self.realm.lexicals, self.realm.global);
        if lexicals.shape(self).lookup(key).is_some() {
            return Ok(lexicals.into());
        }
        Ok(if self.has_property(global, key)? {
            global.into()
        } else {
            Value::UNDEFINED
        })
    }

    fn is_unscopable(&mut self, o: Object, key: PropertyKey) -> Result<bool> {
        let list = self.get(o, PropertyKey::symbol(self.symbols.unscopables))?;
        match list.as_object() {
            Some(list) => Ok(to_boolean(self.get(list, key)?)),
            None => Ok(false),
        }
    }

    /// Reads a variable from what `resolve_dynamic` returned.
    pub(crate) fn get_resolved(
        &mut self,
        holder: Value,
        key: PropertyKey,
        strict: bool,
        or_undefined: bool,
    ) -> Result {
        if holder.is_undefined() {
            if or_undefined {
                return Ok(Value::UNDEFINED);
            }
            return self.throw_reference(&format!("{} is not defined", key.display()));
        }
        let value = if let Some(o) = holder.as_object() {
            if o != self.realm.lexicals && !self.has_property(o, key)? {
                // It went away between the lookup and now.
                if !strict {
                    return Ok(Value::UNDEFINED);
                }
                return self.throw_reference(&format!("{} is not defined", key.display()));
            }
            self.get(o, key)?
        } else {
            let (scope, slot, kind) = scope_slot(holder, key);
            let value = scope.get(slot);
            if kind == BindingKind::Var && value.is_empty() {
                // A derived constructor's `this`, which the code checks itself.
                return Ok(value);
            }
            if kind == BindingKind::Import {
                self.read_import(value, key)?
            } else {
                value
            }
        };
        if value.is_empty() {
            let message = format!("Cannot access '{}' before initialization", key.display());
            return self.throw_reference(&message);
        }
        Ok(value)
    }

    pub(crate) fn put_resolved(
        &mut self,
        holder: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> Result<()> {
        if holder.is_undefined() {
            if strict {
                return self.throw_reference(&format!("{} is not defined", key.display()));
            }
            let global = self.realm.global;
            self.set_with_receiver(global, key, value, global.into())?;
            return Ok(());
        }
        let Some(o) = holder.as_object() else {
            let (scope, slot, kind) = scope_slot(holder, key);
            if kind.is_lexical() && scope.get(slot).is_empty() {
                let message = format!("Cannot access '{}' before initialization", key.display());
                return self.throw_reference(&message);
            }
            match kind {
                BindingKind::Const | BindingKind::Import => {
                    return self.throw_type("Assignment to constant variable.");
                }
                BindingKind::FunctionName if strict => {
                    return self.throw_type("Assignment to constant variable.");
                }
                BindingKind::FunctionName => {}
                _ => scope.set(slot, value),
            }
            return Ok(());
        };
        if o == self.realm.lexicals {
            let current = self.ordinary_own_property(o, key).expect("lexicals stay");
            if current.value.is_empty() {
                let message = format!("Cannot access '{}' before initialization", key.display());
                return self.throw_reference(&message);
            }
            if !current.is_writable() {
                return self.throw_type("Assignment to constant variable.");
            }
        } else if !self.has_property(o, key)? && strict {
            // Asked in sloppy code too: a proxy notices.
            return self.throw_reference(&format!("{} is not defined", key.display()));
        }
        if !self.set_with_receiver(o, key, value, holder)? && strict {
            return self.throw_read_only(holder, key);
        }
        Ok(())
    }

    /// The value of the variable an import names. `reference` is what the
    /// linker put in the import's slot.
    pub(crate) fn read_import(&mut self, reference: Value, key: PropertyKey) -> Result {
        let value = crate::module::read_binding(reference);
        if value.is_empty() {
            let message = format!("Cannot access '{}' before initialization", key.display());
            return self.throw_reference(&message);
        }
        Ok(value)
    }

    pub(crate) fn delete_dynamic(&mut self, scope: Value, key: PropertyKey) -> Result<bool> {
        let holder = self.resolve_dynamic(scope, key)?;
        match holder.as_object() {
            Some(o) if o == self.realm.lexicals => Ok(false),
            Some(o) => self.delete_property(o, key),
            None => Ok(holder.is_undefined()),
        }
    }

    // --- Private elements -----------------------------------------------------------------

    /// Reads `o.#key`. Private elements are properties under private symbols,
    /// which proxies and reflection never see. The cache keeps the symbol as its
    /// holder.
    #[inline]
    pub(crate) fn get_private(&mut self, target: Value, key: Value, ic: *mut Ic) -> Result {
        // SAFETY: the cache belongs to running code; a matching shape proves the
        // offset.
        unsafe {
            if target.is_cell()
                && *(target.0 as *const u32) == (*ic).shape
                && (*ic).holder == key
                && (*ic).kind == IcKind::Inline
            {
                return Ok(*slot_at(target.0 as *const u8, (*ic).offset));
            }
        }
        self.get_private_slow(target, key, ic)
    }

    fn get_private_slow(&mut self, target: Value, symbol: Value, ic: *mut Ic) -> Result {
        let key = PropertyKey(symbol.0);
        if let Some(o) = target.as_object()
            && let Some(property) = self.ordinary_own_property(o, key)
        {
            return match property.accessor() {
                None => {
                    self.learn_private(o, symbol, ic);
                    Ok(property.value)
                }
                Some(a) if a.get().is_undefined() => {
                    self.throw_type(&format!("'{}' was defined without a getter", key.display()))
                }
                Some(a) => self.call_getter(a, target),
            };
        }
        self.throw_private(key, "read")
    }

    #[inline]
    pub(crate) fn put_private(
        &mut self,
        target: Value,
        key: Value,
        value: Value,
        ic: *mut Ic,
    ) -> Result<()> {
        // SAFETY: as `get_private`. This cache only learns what can be written.
        unsafe {
            if target.is_cell()
                && *(target.0 as *const u32) == (*ic).shape
                && (*ic).holder == key
                && (*ic).kind == IcKind::Inline
            {
                *slot_at(target.0 as *const u8, (*ic).offset) = value;
                return Ok(());
            }
        }
        self.put_private_slow(target, key, value, ic)
    }

    fn put_private_slow(
        &mut self,
        target: Value,
        symbol: Value,
        value: Value,
        ic: *mut Ic,
    ) -> Result<()> {
        let key = PropertyKey(symbol.0);
        if let Some(o) = target.as_object() {
            let shape = o.shape(self);
            if let Some((slot, attrs)) = shape.lookup(key) {
                if attrs & attr::ACCESSOR != 0 {
                    // SAFETY: the attribute says what the slot holds.
                    let a = unsafe { crate::object::Accessor::from_slot(o.slot(shape, slot)) };
                    if a.set().is_undefined() {
                        let message = format!("'{}' was defined without a setter", key.display());
                        return self.throw_type(&message);
                    }
                    self.call(a.set(), target, &[value])?;
                } else if attrs & attr::WRITABLE == 0 {
                    let message = format!("Private method '{}' is not writable", key.display());
                    return self.throw_type(&message);
                } else {
                    self.learn_private(o, symbol, ic);
                    o.set_slot(shape, slot, value);
                }
                return Ok(());
            }
        }
        self.throw_private(key, "write")
    }

    /// Keeps the place of a private field or method, which only the object
    /// itself can have.
    fn learn_private(&mut self, o: Object, symbol: Value, ic: *mut Ic) {
        let (shape, key) = (o.shape(self), PropertyKey(symbol.0));
        if !shape.is_settled() {
            return;
        }
        let (slot, _) = shape.lookup(key).expect("the caller found it");
        let (inline, offset) = place(shape, slot);
        let kind = if inline {
            IcKind::Inline
        } else {
            IcKind::Slots
        };
        let id = shape.cache_id();
        self.fill(ic, id, kind, offset, symbol);
        self.shared.learn(id, key.0, kind, offset, Value::EMPTY, 0);
    }

    #[cold]
    fn throw_private<T>(&mut self, key: PropertyKey, verb: &str) -> Result<T> {
        let message = format!(
            "Cannot {verb} private member {} {} an object whose class did not declare it",
            key.display(),
            if verb == "read" { "from" } else { "to" },
        );
        self.throw_type(&message)
    }

    pub(crate) fn define_private(
        &mut self,
        target: Value,
        key: Value,
        value: Value,
        kind: u8,
        ic: *mut Ic,
    ) -> Result<()> {
        use opon_bytecode::isa::method_flag as f;
        let symbol = key;
        let key = PropertyKey(key.0);
        let o = target.as_object().expect("`this` is an object");
        // SAFETY: the cache belongs to running code, or there is none; a
        // matching shape proves the offset.
        unsafe {
            if !ic.is_null()
                && o.shape_id() == (*ic).shape
                && (*ic).holder == symbol
                && (*ic).kind == IcKind::AddInline
            {
                o.set_shape_id((*ic).new_shape);
                *slot_at(o.addr() as *const u8, (*ic).offset) = value;
                return Ok(());
            }
        }
        let current = self.ordinary_own_property(o, key);
        let pair = matches!(kind, f::GETTER | f::SETTER);
        if current.is_some_and(|c| !(pair && c.accessor().is_some())) {
            let message = format!(
                "Cannot initialize {} twice on the same object",
                key.display()
            );
            return self.throw_type(&message);
        }
        if self.refuses_private(o) {
            return self.throw_type("Cannot define a private element on a non-extensible object");
        }
        self.materialize_function(o);
        if !pair {
            let attrs = if kind == f::FIELD {
                attr::WRITABLE
            } else {
                attr::NONE
            };
            let before = o.shape(self);
            self.add_slot(o, key, value, attrs);
            let after = o.shape(self);
            let plain = !o.has_flag(flag::IS_PROTOTYPE | flag::LAZY_FUNCTION | flag::EXOTIC)
                && !before.is_dictionary()
                && !after.is_dictionary();
            if plain && before.count() < before.inline_cap() {
                let (_, offset) = place(before, before.count());
                let id = before.cache_id();
                self.fill_addition(ic, id, IcKind::AddInline, offset, symbol, after);
            }
            return Ok(());
        }
        let old = current.and_then(|c| c.accessor());
        let (mut get, mut set) =
            old.map_or((Value::UNDEFINED, Value::UNDEFINED), |a| (a.get(), a.set()));
        // A getter may only join a setter, and the other way round.
        if !(if kind == f::GETTER { get } else { set }).is_undefined() {
            let message = format!(
                "Cannot initialize {} twice on the same object",
                key.display()
            );
            return self.throw_type(&message);
        }
        if kind == f::GETTER {
            get = value
        } else {
            set = value
        }
        let accessor = self.new_accessor(get, set).to_slot();
        self.put_own(o, key, accessor, attr::ACCESSOR);
        Ok(())
    }

    /// The nonextensible-applies-to-private proposal.
    fn refuses_private(&self, o: Object) -> bool {
        o.has_flag(flag::NON_EXTENSIBLE)
    }

    /// Defines a method or accessor of a class or object literal.
    pub(crate) fn define_method(
        &mut self,
        target: Value,
        key: Value,
        f: Value,
        flags: u8,
    ) -> Result<()> {
        use opon_bytecode::isa::method_flag as m;
        let o = target.as_object().expect("a class or literal");
        let function = f.as_object().expect("a method");
        let key = self.to_property_key(key)?;
        let kind = flags & m::KIND;
        if flags & m::SET_NAME != 0 {
            let prefix = match kind {
                m::GETTER => Some("get"),
                m::SETTER => Some("set"),
                _ => None,
            };
            self.set_function_name(function, key, prefix);
        }
        let mut desc = Descriptor {
            enumerable: Some(flags & m::ENUMERABLE != 0),
            configurable: Some(true),
            ..Descriptor::default()
        };
        match kind {
            m::GETTER => desc.get = Some(f),
            m::SETTER => desc.set = Some(f),
            _ => {
                desc.value = Some(f);
                desc.writable = Some(true);
            }
        }
        self.define_or_throw(o, key, &desc)
    }
}

/// The scope, slot and kind of a variable a scope is known to have.
fn scope_slot(holder: Value, key: PropertyKey) -> (Scope, usize, BindingKind) {
    // SAFETY: `resolve_dynamic` returns scopes and objects, and this is no
    // object.
    let scope = unsafe { Scope::from_value(holder) };
    let info = Internal::<ScopeInfo>::from_value(scope.info()).expect("found by name");
    let slot = info
        .names
        .iter()
        .position(|n| n.0 == key)
        .expect("found by name");
    (scope, slot, info.names[slot].1)
}
