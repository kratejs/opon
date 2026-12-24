//! The small routines of `crate::stubs` for ARM64, where the words on what each
//! is for are.
//!
//! Arguments come in `x16` and `x15`, the answer goes to `x16`. Called with
//! `blr`, they change `x11` to `x17`, `x30`, `d0`, `d1` and the flags only,
//! none of which a value lives in: see `GENERAL` in `emit`. That is enough for
//! all but the calls of Rust functions, which save the rest.

use super::asm::*;
use super::baseline::{NOT_CELL, RT, TAG};
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::machine::Address;
use opon_vm::native::{self, Stubs, layout as at};
use opon_vm::shared::{self, Entry, how};
use opon_vm::string::str_flag;
use std::mem::offset_of;

/// Arguments, and the first also the answer.
const A: u8 = 16;
const B: u8 = 15;
/// More scratch registers.
const T: u8 = 14;
const U: u8 = 13;
const V: u8 = 12;
const W: u8 = 11;

const KIND: i32 = at::CELL_KIND as i32;
/// `StringCell::len`
const STRING_LEN: i32 = 8;
const STRING_DATA: i32 = opon_vm::string::STRING_DATA as i32;

/// Flags as they are in the word at `CELL_KIND`.
fn flags(flags: u16) -> u64 {
    (flags as u64) << 16
}

/// Where each stub starts in the code.
pub struct Offsets {
    truth: usize,
    equal: usize,
    get: usize,
    get_keyed: usize,
    put: usize,
    put_keyed: usize,
    unit: usize,
    concat: usize,
    next_in_map: usize,
    next_in_set: usize,
}
impl Offsets {
    /// Tells where they are once the code is at `start`.
    pub fn fill(&self, stubs: &mut Stubs, start: *const u8) {
        let at = |offset: usize| start.wrapping_add(offset);
        stubs.truth = at(self.truth);
        stubs.equal = at(self.equal);
        stubs.get = at(self.get);
        stubs.get_keyed = at(self.get_keyed);
        stubs.put = at(self.put);
        stubs.put_keyed = at(self.put_keyed);
        stubs.unit = at(self.unit);
        stubs.concat = at(self.concat);
        stubs.next_in_map = at(self.next_in_map);
        stubs.next_in_set = at(self.next_in_set);
    }
}

pub fn emit(a: &mut Asm) -> Offsets {
    let (get, put) = (get(a), put(a));
    Offsets {
        truth: truth(a),
        equal: equal(a),
        get,
        get_keyed: keyed(a, get, false),
        put,
        put_keyed: keyed(a, put, true),
        unit: unit(a),
        concat: concat(a),
        next_in_map: next_entry(a, true),
        next_in_set: next_entry(a, false),
    }
}

/// Calls the stub at an offset in the runtime.
pub fn call(a: &mut Asm, stub: usize) {
    a.load(TMP, Mem::at(RT, stub as i32));
    a.call_reg(TMP);
}

fn here(a: &mut Asm, jumps: Vec<usize>) {
    let to = a.pos();
    jumps.into_iter().for_each(|at| a.patch(at, to));
}
fn answer(a: &mut Asm, value: u64) {
    a.imm(A, value);
    a.ret(LR);
}
fn answer_if(a: &mut Asm, cc: C) {
    a.cset(A, cc);
    a.ret(LR);
}
/// The kind of the cell whose word at `CELL_KIND` is in `word`.
fn kind_of(a: &mut Asm, dst: u8, word: u8) {
    a.logic_imm(Logic::And, false, dst, word, 0xFF);
}

/// Calls a Rust function with `A` and `B`, and returns its answer.
fn call_rust(a: &mut Asm, function: Address) {
    /// `x0` to `x10` and `x30`; `d2` to `d7` and `d16` to `d31`.
    const GENERAL: [(u8, u8); 6] = [(0, 1), (2, 3), (4, 5), (6, 7), (8, 9), (10, LR)];
    const FLOATS: [u8; 11] = [2, 4, 6, 16, 18, 20, 22, 24, 26, 28, 30];
    const BYTES: i64 = 16 * (GENERAL.len() + FLOATS.len()) as i64;
    let float_at = |i: usize| 16 * (GENERAL.len() + i) as i32;
    a.add_imm(true, SP, SP, -BYTES);
    for (i, (x, y)) in GENERAL.into_iter().enumerate() {
        a.store_pair(SP, 16 * i as i32, x, y);
    }
    for (i, x) in FLOATS.into_iter().enumerate() {
        a.store_pair_float(SP, float_at(i), x, x + 1);
    }
    a.mov(0, A);
    a.mov(1, B);
    a.imm(A, function.word());
    a.call_reg(A);
    a.mov(A, 0);
    for (i, (x, y)) in GENERAL.into_iter().enumerate() {
        a.load_pair(x, y, SP, 16 * i as i32);
    }
    for (i, x) in FLOATS.into_iter().enumerate() {
        a.load_pair_float(x, x + 1, SP, float_at(i));
    }
    a.add_imm(true, SP, SP, BYTES);
    a.ret(LR);
}

/// The truth of the value in `A`.
fn truth(a: &mut Asm) -> usize {
    let start = a.pos();
    // Null, undefined, booleans and the empty value: the lowest bit tells.
    a.cmp_imm(true, A, 16);
    let special = a.jump_if(C::Lo);
    a.test(true, A, NOT_CELL);
    let number = a.jump_if(C::Ne);
    a.load32(T, Mem::at(A, KIND));
    kind_of(a, U, T);
    a.cmp_imm(false, U, Kind::Object as i64);
    let string = a.jump_if(C::Lo);
    a.test_imm(false, T, flags(flag::IS_HTMLDDA));
    answer_if(a, C::Eq);
    here(a, vec![string]);
    a.cmp_imm(false, U, Kind::String as i64);
    let other = a.jump_if(C::Ne);
    a.load32(T, Mem::at(A, STRING_LEN));
    a.cmp_imm(false, T, 0);
    answer_if(a, C::Ne);
    here(a, vec![special]);
    a.logic_imm(Logic::And, true, A, A, 1);
    a.ret(LR);
    here(a, vec![number]);
    a.cmp(true, A, TAG);
    let double = a.jump_if(C::Lo);
    a.cmp_imm(false, A, 0);
    answer_if(a, C::Ne);
    here(a, vec![double]);
    // Adding the tag takes off the double offset, modulo 2^64.
    a.add(true, A, A, TAG);
    a.float_of_bits(0, A);
    a.float1(F1::Abs, 0, 0);
    a.fcmp_zero(0);
    // Not for NaN.
    answer_if(a, C::Gt);
    here(a, vec![other]);
    call_rust(a, Address::of1(native::truthy));
    start
}

/// Whether `A === B`.
fn equal(a: &mut Asm) -> usize {
    let start = a.pos();
    a.cmp(true, A, B);
    let differ = a.jump_if(C::Ne);
    // The same word is the same value, unless it is NaN, which has one word.
    a.cmp_imm(true, A, Value::NAN.0 as i64);
    answer_if(a, C::Ne);
    here(a, vec![differ]);
    let mut no = Vec::new();
    // There is one word for each special value.
    a.cmp_imm(true, A, 16);
    no.push(a.jump_if(C::Lo));
    a.cmp_imm(true, B, 16);
    no.push(a.jump_if(C::Lo));
    a.test(true, A, NOT_CELL);
    let number = a.jump_if(C::Ne);
    a.test(true, B, NOT_CELL);
    no.push(a.jump_if(C::Ne));
    // Two cells. Only strings and BigInts are more than their address.
    a.load32(T, Mem::at(A, KIND));
    a.load32(U, Mem::at(B, KIND));
    kind_of(a, V, T);
    a.cmp_imm(false, V, Kind::String as i64);
    let no_string = a.jump_if(C::Ne);
    kind_of(a, V, U);
    a.cmp_imm(false, V, Kind::String as i64);
    no.push(a.jump_if(C::Ne));
    // Interned strings are equal only to themselves.
    a.logic(Logic::And, false, V, T, U);
    a.test_imm(false, V, flags(str_flag::INTERNED));
    no.push(a.jump_if(C::Ne));
    a.load32(V, Mem::at(A, STRING_LEN));
    a.load32(W, Mem::at(B, STRING_LEN));
    a.cmp(false, V, W);
    no.push(a.jump_if(C::Ne));
    // Two flat Latin-1 strings are compared here, eight bytes at a time.
    a.logic(Logic::Or, false, T, T, U);
    let special = str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE;
    a.test_imm(false, T, flags(special));
    let elsewhere = a.jump_if(C::Ne);
    // Equal lengths, now less eight, so that this is where the last eight start.
    a.subs_imm(true, V, V, 8);
    let short = a.jump_if(C::Ls);
    let next = a.pos();
    a.load(T, Mem::idx(A, V, 1, STRING_DATA));
    a.load(U, Mem::idx(B, V, 1, STRING_DATA));
    a.cmp(true, T, U);
    no.push(a.jump_if(C::Ne));
    a.subs_imm(true, V, V, 8);
    let more = a.jump_if(C::Hi);
    a.patch(more, next);
    // Only the first eight are left, some of which have been compared.
    a.imm(V, 0);
    here(a, vec![short]);
    a.cmp_imm(true, V, -8);
    let empty = a.jump_if(C::Eq);
    // Cells have room for eight bytes. Those past the end are shifted out.
    a.load(T, Mem::at(A, STRING_DATA));
    a.load(U, Mem::at(B, STRING_DATA));
    a.logic(Logic::Xor, true, T, T, U);
    a.sub(true, V, ZR, V);
    a.shift_imm(Shift::Lsl, true, V, V, 3);
    a.shift(Shift::Lsl, true, T, T, V);
    no.push(a.jump_if(If::NonZero(true, T)));
    here(a, vec![empty]);
    answer(a, 1);
    here(a, vec![no_string]);
    a.cmp_imm(false, V, Kind::BigInt as i64);
    no.push(a.jump_if(C::Ne));
    here(a, vec![elsewhere]);
    let compare = a.pos();
    call_rust(a, Address::of2(native::strict_equals));
    // A number is equal to one in the other encoding only.
    here(a, vec![number]);
    a.test(true, B, NOT_CELL);
    no.push(a.jump_if(C::Eq));
    a.cmp(true, A, TAG);
    a.ccmp(true, B, TAG, 0, C::Hs);
    let doubles = a.jump_if(C::Lo);
    a.patch(doubles, compare);
    here(a, no);
    answer(a, 0);
    start
}

/// The code unit of the string in `A` at `B`, which is inside it.
fn unit(a: &mut Asm) -> usize {
    let start = a.pos();
    a.load32(T, Mem::at(A, KIND));
    a.test_imm(false, T, flags(str_flag::ROPE));
    let rope = a.jump_if(C::Ne);
    a.test_imm(false, T, flags(str_flag::SLICE));
    let flat = a.jump_if(C::Eq);
    // The flat string it is a part of, and from where on.
    a.load32(U, Mem::at(A, STRING_DATA + 8));
    a.add(false, B, B, U);
    a.load(A, Mem::at(A, STRING_DATA));
    a.load32(T, Mem::at(A, KIND));
    here(a, vec![flat]);
    a.test_imm(false, T, flags(str_flag::TWO_BYTE));
    let wide = a.jump_if(C::Ne);
    a.load8(A, Mem::idx(A, B, 1, STRING_DATA));
    a.ret(LR);
    here(a, vec![wide]);
    a.load_as(Move::U16, A, Mem::idx(A, B, 2, STRING_DATA));
    a.ret(LR);
    here(a, vec![rope]);
    call_rust(a, Address::of2(native::char_code_at));
    start
}

/// Steps the iterator in `A` if it is one of a map, or else of a set, that has
/// a next entry right there. The answer is the address of what it gives, a
/// value, or with 1 in `B` a key and a value; or 0, with nothing done.
fn next_entry(a: &mut Asm, of_map: bool) -> usize {
    use opon_vm::builtins::collections::layout as at_table;
    let start = a.pos();
    let mut miss = Vec::new();
    let of_iterator = |offset: usize| Mem::at(A, offset as i32);
    let of_table = |offset: usize| Mem::at(T, offset as i32);
    a.load(T, of_iterator(at_table::OPS));
    a.cmp_imm(true, T, at_table::ops()[!of_map as usize] as i64);
    miss.push(a.jump_if(C::Ne));
    a.load32(U, of_iterator(at_table::KIND));
    a.cmp_imm(false, U, at_table::ENTRIES as i64);
    a.cset(V, C::Eq);
    a.cmp(false, V, B);
    miss.push(a.jump_if(C::Ne));
    // Undefined when the iterator is done.
    a.load(T, of_iterator(at_table::TARGET));
    a.test(true, T, NOT_CELL);
    miss.push(a.jump_if(C::Ne));
    a.load32(V, of_table(at_table::TABLE_EPOCH));
    a.load32(B, of_iterator(at_table::EPOCH));
    a.cmp(false, V, B);
    miss.push(a.jump_if(C::Ne));
    a.load(V, of_iterator(at_table::AT));
    a.load(B, of_table(at_table::TABLE_FIRST));
    a.cmp(true, V, B);
    a.csel(true, V, B, V, C::Lo);
    let next = a.pos();
    a.load(B, of_table(at_table::TABLE_COUNT));
    a.cmp(true, V, B);
    miss.push(a.jump_if(C::Hs));
    let (size, serial) = if of_map {
        (at_table::MAP_ENTRY, at_table::SERIAL_IN_MAP)
    } else {
        (at_table::SET_ENTRY, at_table::SERIAL_IN_SET)
    };
    a.imm(B, size as u64);
    a.mul(true, B, V, B);
    a.load(W, of_table(at_table::TABLE_DATA));
    a.add(true, W, W, B);
    a.add_imm(true, V, V, 1);
    // Removed entries have no key.
    a.load(B, Mem::at(W, 0));
    let removed = a.jump_if(If::Zero(true, B));
    a.patch(removed, next);
    a.store(of_iterator(at_table::AT), V);
    a.load(V, Mem::at(W, serial as i32));
    a.add_imm(true, V, V, 1);
    a.store(of_iterator(at_table::SERIAL), V);
    a.mov(A, W);
    if of_map {
        a.cmp_imm(false, U, at_table::VALUES as i64);
        let key = a.jump_if(C::Ne);
        a.add_imm(true, A, A, 8);
        here(a, vec![key]);
    }
    a.ret(LR);
    here(a, miss);
    answer(a, 0);
    start
}

/// The strings in `A` and `B` joined, or 0 if Rust has to do it: the first
/// free cell of its size is taken, but none is made.
fn concat(a: &mut Asm) -> usize {
    use opon_vm::string::{MAX_LENGTH, ROPE_MIN, string_header_bits};
    let start = a.pos();
    let mut miss = Vec::new();
    // `T` is the length of the second, then of both; `U` that of the first.
    a.load32(T, Mem::at(B, STRING_LEN));
    let left = a.jump_if(If::Zero(false, T));
    a.load32(U, Mem::at(A, STRING_LEN));
    let right = a.jump_if(If::Zero(false, U));
    a.add(false, T, T, U);
    a.cmp_imm(false, T, ROPE_MIN as i64);
    let short = a.jump_if(C::Lo);
    a.cmp_imm(false, T, MAX_LENGTH as i64);
    miss.push(a.jump_if(C::Hi));

    // Takes the first cell of the list whose address is in `V` into `W`.
    let take = |a: &mut Asm, miss: &mut Vec<usize>| {
        miss.push(a.jump_if(If::Zero(true, V)));
        a.load(W, Mem::at(V, 0));
        miss.push(a.jump_if(If::Zero(true, W)));
        // Nothing here needs the assembler's register.
        a.load(TMP, Mem::at(W, 8));
        a.store(Mem::at(V, 0), TMP);
    };
    // A rope: its header, its length without a hash, and the two.
    a.load(V, Mem::at(RT, at::RT_CELLS_32 as i32));
    take(a, &mut miss);
    a.store(Mem::at(W, 8), T);
    a.store(Mem::at(W, STRING_DATA), A);
    a.store(Mem::at(W, STRING_DATA + 8), B);
    // It has wide text if one of them has.
    a.load32(T, Mem::at(A, KIND));
    a.load32(U, Mem::at(B, KIND));
    a.logic(Logic::Or, false, T, T, U);
    a.logic_imm(Logic::And, false, T, T, flags(str_flag::TWO_BYTE));
    a.shift_imm(Shift::Lsl, true, T, T, 32);
    a.imm(U, string_header_bits(str_flag::ROPE));
    a.logic(Logic::Or, true, T, T, U);
    a.store(Mem::at(W, 0), T);
    a.mov(A, W);
    a.ret(LR);

    // A short text is copied, eight bytes at a time. Cells have room for what
    // is read past the ends, and the new one for what is written.
    here(a, vec![short]);
    a.load32(V, Mem::at(A, KIND));
    a.load32(W, Mem::at(B, KIND));
    a.logic(Logic::Or, false, V, V, W);
    let special = str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE;
    a.test_imm(false, V, flags(special));
    miss.push(a.jump_if(C::Ne));
    a.load(V, Mem::at(RT, at::RT_CELLS_48 as i32));
    a.load(W, Mem::at(RT, at::RT_CELLS_32 as i32));
    a.cmp_imm(false, T, 16 - 7);
    a.csel(true, V, V, W, C::Hi);
    take(a, &mut miss);
    a.store(Mem::at(W, 8), T);
    a.imm(V, string_header_bits(0));
    a.store(Mem::at(W, 0), V);
    // From the last eight bytes that start at a multiple of eight down.
    let copy = |a: &mut Asm, from: u8, count: u8, to: u8| {
        a.add_imm(true, count, count, -1);
        a.logic_imm(Logic::And, true, count, count, !7);
        let next = a.pos();
        a.load(V, Mem::idx(from, count, 1, STRING_DATA));
        a.store(Mem::idx(to, count, 1, STRING_DATA), V);
        a.subs_imm(true, count, count, 8);
        let more = a.jump_if(C::Hs);
        a.patch(more, next);
    };
    a.sub(true, T, T, U);
    // The first length is needed once more.
    a.float_of_bits(0, U);
    copy(a, A, U, W);
    a.bits_of(A, 0);
    a.add(true, A, A, W);
    copy(a, B, T, A);
    a.mov(A, W);
    here(a, vec![left]);
    a.ret(LR);
    here(a, vec![right]);
    a.mov(A, B);
    a.ret(LR);
    here(a, miss);
    answer(a, 0);
    start
}

fn field(offset: usize) -> Mem {
    Mem::at(U, offset as i32)
}
/// Leaves the address of the entry for the cell in `A` and the key in `B` in
/// `U`. Adds jumps for when there is none. Clobbers `T`, `V` and `W`.
fn find(a: &mut Asm, miss: &mut Vec<usize>) {
    const _: () = assert!(size_of::<Entry>() == 32);
    let table = Mem::at(RT, at::RT_SHARED as i32);
    a.load32(T, Mem::at(A, 0));
    a.imm(U, shared::SPREAD as u64);
    a.mul(false, U, T, U);
    a.shift_imm(Shift::Lsr, true, V, B, 4);
    a.add(false, W, U, V);
    a.logic_imm(Logic::And, false, W, W, shared::SIZE as u64 - 1);
    a.load(V, table);
    a.add_shifted(true, U, V, W, 5);
    a.load32(V, field(offset_of!(Entry, shape)));
    a.cmp(false, V, T);
    let other_shape = a.jump_if(C::Ne);
    a.load(V, field(offset_of!(Entry, key)));
    a.cmp(true, V, B);
    let found = a.jump_if(C::Eq);
    here(a, vec![other_shape]);
    // The second place: the other one of the pair.
    a.load(V, table);
    a.logic_imm(Logic::Xor, false, W, W, 1);
    a.add_shifted(true, U, V, W, 5);
    a.load32(V, field(offset_of!(Entry, shape)));
    a.cmp(false, V, T);
    miss.push(a.jump_if(C::Ne));
    a.load(V, field(offset_of!(Entry, key)));
    a.cmp(true, V, B);
    miss.push(a.jump_if(C::Ne));
    here(a, vec![found]);
}
/// Clobbers `T` and `W`.
fn need_epoch(a: &mut Asm, miss: &mut Vec<usize>) {
    a.load32(T, field(offset_of!(Entry, epoch)));
    a.load32(W, Mem::at(RT, at::RT_EPOCH as i32));
    a.cmp(false, T, W);
    miss.push(a.jump_if(C::Ne));
}

/// The property of the cell in `A` with the key in `B`, or 0 if the table does
/// not tell.
fn get(a: &mut Asm) -> usize {
    let start = a.pos();
    let mut miss = Vec::new();
    find(a, &mut miss);
    a.load(V, field(offset_of!(Entry, holder)));
    let own = a.jump_if(If::Zero(true, V));
    need_epoch(a, &mut miss);
    a.mov(A, V);
    here(a, vec![own]);
    a.load32(V, field(offset_of!(Entry, how)));
    a.load32(U, field(offset_of!(Entry, offset)));
    a.cmp_imm(false, V, how::FAR as i64);
    let special = a.jump_if(C::Hi);
    let inline = a.jump_if(C::Ne);
    a.load(A, Mem::at(A, at::OBJECT_SLOTS as i32));
    here(a, vec![inline]);
    a.load(A, Mem::idx(A, U, 1, 0));
    a.ret(LR);
    here(a, vec![special]);
    a.cmp_imm(false, V, how::ARRAY_LENGTH as i64);
    let string = a.jump_if(C::Lo);
    let array = a.jump_if(C::Eq);
    answer(a, Value::UNDEFINED.0);
    here(a, vec![string]);
    a.load32(A, Mem::at(A, STRING_LEN));
    a.logic(Logic::Or, true, A, A, TAG);
    a.ret(LR);
    here(a, vec![array]);
    a.load32(A, Mem::at(A, at::ARRAY_LENGTH as i32));
    // Longer arrays than an int32 can count.
    miss.push(a.jump_if(If::Set(A, 31)));
    a.logic(Logic::Or, true, A, A, TAG);
    a.ret(LR);
    here(a, miss);
    answer(a, 0);
    start
}

/// As `get` or `put` at `stub`, for any value as key in `B`: strings that are
/// no interned names, and what is neither string nor symbol, are not found.
fn keyed(a: &mut Asm, stub: usize, writes: bool) -> usize {
    let start = a.pos();
    let mut miss = Vec::new();
    a.test(true, B, NOT_CELL);
    miss.push(a.jump_if(C::Ne));
    miss.push(a.jump_if(If::Zero(true, B)));
    // Whether it is flat, interned and no index. Leaves the kind and flags in
    // `T`.
    let check = |a: &mut Asm| {
        a.load32(T, Mem::at(B, KIND));
        let mask = str_flag::INTERNED | str_flag::IS_INDEX | str_flag::SLICE | str_flag::ROPE;
        a.logic_imm(Logic::And, false, U, T, flags(mask) | 0xFF);
        let name = flags(str_flag::INTERNED) | Kind::String as u64;
        a.cmp_imm(false, U, name as i64);
    };
    check(a);
    let name = a.jump_if(C::Eq);
    kind_of(a, U, T);
    a.cmp_imm(false, U, Kind::Symbol as i64);
    let symbol = a.jump_if(C::Eq);
    a.cmp_imm(false, U, Kind::String as i64);
    miss.push(a.jump_if(C::Ne));
    // A string that was interned before refers to the one that is.
    a.test_imm(false, T, flags(str_flag::SLICE));
    miss.push(a.jump_if(C::Eq));
    a.load32(V, Mem::at(B, STRING_LEN));
    a.load(B, Mem::at(B, STRING_DATA));
    a.load32(T, Mem::at(B, STRING_LEN));
    a.cmp(false, V, T);
    miss.push(a.jump_if(C::Ne));
    check(a);
    miss.push(a.jump_if(C::Ne));
    here(a, vec![name, symbol]);
    if writes {
        a.logic_imm(Logic::Or, true, B, B, shared::WRITE);
    }
    let at = a.jump();
    a.patch(at, stub);
    here(a, miss);
    answer(a, 0);
    start
}

/// Assigns `Runtime::native_value` to the property of the cell in `A` with the
/// key in `B`, which has the bit `WRITE`. The answer is 0 if the table does not
/// tell how, and otherwise 1.
fn put(a: &mut Asm) -> usize {
    let start = a.pos();
    let mut miss = Vec::new();
    find(a, &mut miss);
    a.load(V, field(offset_of!(Entry, holder)));
    let own = a.jump_if(If::Zero(true, V));
    need_epoch(a, &mut miss);
    // It gets the property with this, and the new shape.
    a.store32(Mem::at(A, 0), V);
    here(a, vec![own]);
    a.load32(T, field(offset_of!(Entry, offset)));
    a.load32(V, field(offset_of!(Entry, how)));
    a.cmp_imm(false, V, how::FAR as i64);
    let inline = a.jump_if(C::Ne);
    a.load(A, Mem::at(A, at::OBJECT_SLOTS as i32));
    here(a, vec![inline]);
    a.load(V, Mem::at(RT, at::RT_NATIVE_VALUE as i32));
    a.store(Mem::idx(A, T, 1, 0), V);
    answer(a, 1);
    here(a, miss);
    answer(a, 0);
    start
}
