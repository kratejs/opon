//! Small routines that code of both tiers calls instead of Rust functions, for
//! what is asked often and mostly answered in a few instructions. They change
//! `rax`, `rcx`, `xmm0`, `xmm1` and the flags only, so their callers need not
//! save anything. Called at an aligned stack, as Rust functions are.

use crate::asm::*;
use opon_vm::Value;
use opon_vm::cell::{Kind, flag};
use opon_vm::machine::Address;
use opon_vm::native::{self, layout as at};
use opon_vm::shared::{self, Entry, how};
use opon_vm::string::str_flag;
use std::mem::offset_of;

const RT: u8 = R12;
const TAG: u8 = R13;
const NOT_CELL: u8 = R15;

/// Where each stub starts in the code.
pub struct Offsets {
    pub truth: usize,
    pub equal: usize,
    pub get: usize,
    pub get_keyed: usize,
    pub put: usize,
    pub put_keyed: usize,
    pub unit: usize,
    pub concat: usize,
    pub next_in_map: usize,
    pub next_in_set: usize,
}

/// Registers that Rust functions may change and the stubs promise to keep.
const KEPT: [u8; 7] = [RDX, RSI, RDI, R8, R9, R10, R11];
const KEPT_FLOATS: std::ops::Range<u8> = 2..16;

/// Offsets in cells, from `CELL_KIND`: the flags are two bytes further.
const KIND: i32 = at::CELL_KIND as i32;
const FLAGS_SHIFT: u32 = 16;
/// `StringCell::len`
const STRING_LEN: i32 = 8;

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

fn here(a: &mut Asm, jumps: Vec<usize>) {
    let to = a.pos();
    jumps.into_iter().for_each(|at| a.patch(at, to));
}

/// Calls a Rust function that takes its arguments from `rax` and `rcx` and
/// returns 0 or 1, then returns with the flags set by the answer.
fn call_rust(a: &mut Asm, function: Address) {
    KEPT.iter().for_each(|&r| a.push(r));
    // Seven words and the return address: the stack is aligned again.
    let floats = KEPT_FLOATS.len() as i32 * 8;
    a.alu_imm(Alu::Sub, true, RSP, floats);
    for (i, x) in KEPT_FLOATS.enumerate() {
        a.storesd(Mem::at(RSP, i as i32 * 8), x);
    }
    a.mov(RDI, RAX);
    a.mov(RSI, RCX);
    a.imm(RAX, function.word());
    a.call_reg(RAX);
    for (i, x) in KEPT_FLOATS.enumerate() {
        a.loadsd(x, Mem::at(RSP, i as i32 * 8));
    }
    a.alu_imm(Alu::Add, true, RSP, floats);
    KEPT.iter().rev().for_each(|&r| a.pop(r));
    a.test(false, RAX, RAX);
    a.ret();
}

fn answer(a: &mut Asm, holds: bool) {
    a.imm(RAX, holds as u64);
    a.test(false, RAX, RAX);
    a.ret();
}
/// Returns whether the condition holds.
fn answer_if(a: &mut Asm, cc: C) {
    a.setcc(cc, RAX);
    a.test(false, RAX, RAX);
    a.ret();
}

/// The truth of the value in `rax`: 0 or 1 there, and in the flags.
fn truth(a: &mut Asm) -> usize {
    let start = a.pos();
    // Null, undefined, booleans and the empty value: the lowest bit tells.
    a.alu_imm(Alu::Cmp, true, RAX, 16);
    let special = a.jcc(C::B);
    a.test(true, RAX, NOT_CELL);
    let number = a.jcc(C::Ne);
    a.load32(RCX, Mem::at(RAX, KIND));
    a.cmp_mem8_imm(Mem::at(RAX, KIND), Kind::Object as u8);
    let string = a.jcc(C::B);
    a.alu_imm(
        Alu::And,
        false,
        RCX,
        (flag::IS_HTMLDDA as i32) << FLAGS_SHIFT,
    );
    answer_if(a, C::E);
    here(a, vec![string]);
    a.cmp_mem8_imm(Mem::at(RAX, KIND), Kind::String as u8);
    let other = a.jcc(C::Ne);
    a.cmp_mem32_imm(Mem::at(RAX, STRING_LEN), 0);
    answer_if(a, C::Ne);
    here(a, vec![special]);
    a.alu_imm(Alu::And, false, RAX, 1);
    a.ret();
    here(a, vec![number]);
    a.alu(Alu::Cmp, true, RAX, TAG);
    let double = a.jcc(C::B);
    a.test(false, RAX, RAX);
    answer_if(a, C::Ne);
    here(a, vec![double]);
    // Adding the tag takes off the double offset, modulo 2^64.
    a.alu(Alu::Add, true, RAX, TAG);
    a.movq_to_xmm(0, RAX);
    a.xorpd(1, 1);
    a.ucomisd(0, 1);
    // Equal, or NaN.
    let zero = a.jcc(C::E);
    answer(a, true);
    here(a, vec![zero]);
    answer(a, false);
    here(a, vec![other]);
    call_rust(a, Address::of1(native::truthy));
    start
}

/// Whether `rax === rcx`: 0 or 1 in `rax`, and in the flags.
fn equal(a: &mut Asm) -> usize {
    let start = a.pos();
    a.alu(Alu::Cmp, true, RAX, RCX);
    let differ = a.jcc(C::Ne);
    // The same word is the same value, unless it is NaN, which has one word.
    a.imm(RCX, Value::NAN.0);
    a.alu(Alu::Cmp, true, RAX, RCX);
    answer_if(a, C::Ne);
    here(a, vec![differ]);
    let mut no = Vec::new();
    // There is one word for each special value.
    a.alu_imm(Alu::Cmp, true, RAX, 16);
    no.push(a.jcc(C::B));
    a.alu_imm(Alu::Cmp, true, RCX, 16);
    no.push(a.jcc(C::B));
    a.test(true, RAX, NOT_CELL);
    let number = a.jcc(C::Ne);
    a.test(true, RCX, NOT_CELL);
    no.push(a.jcc(C::Ne));
    // Two cells. Only strings and BigInts are more than their address.
    a.push(RDX);
    a.load32(RDX, Mem::at(RAX, KIND));
    // The kind of one with the flags that both have.
    a.alu_mem(Alu::And, false, RDX, Mem::at(RCX, KIND));
    a.cmp_mem8_imm(Mem::at(RAX, KIND), Kind::String as u8);
    let no_string = a.jcc(C::Ne);
    a.cmp_mem8_imm(Mem::at(RCX, KIND), Kind::String as u8);
    let mut no_popped = vec![a.jcc(C::Ne)];
    // Interned strings are equal only to themselves.
    a.alu_imm(
        Alu::And,
        false,
        RDX,
        (str_flag::INTERNED as i32) << FLAGS_SHIFT,
    );
    no_popped.push(a.jcc(C::Ne));
    a.load32(RDX, Mem::at(RAX, STRING_LEN));
    a.cmp32_mem(RDX, Mem::at(RCX, STRING_LEN));
    no_popped.push(a.jcc(C::Ne));
    // Two flat Latin-1 strings are compared here, eight bytes at a time.
    let special = str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE;
    let special = (special as i32) << FLAGS_SHIFT;
    a.test_mem32_imm(Mem::at(RAX, KIND), special);
    let mut elsewhere = vec![a.jcc(C::Ne)];
    a.test_mem32_imm(Mem::at(RCX, KIND), special);
    elsewhere.push(a.jcc(C::Ne));
    let data = opon_vm::string::STRING_DATA as i32;
    // Equal lengths, now less eight, so that this is where the last eight start.
    a.push(RSI);
    a.alu_imm(Alu::Sub, true, RDX, 8);
    let short = a.jcc(C::Be);
    let next = a.pos();
    a.load(RSI, Mem::idx(RAX, RDX, 1, data));
    a.cmp_mem(RSI, Mem::idx(RCX, RDX, 1, data));
    let mut unequal = vec![a.jcc(C::Ne)];
    a.alu_imm(Alu::Sub, true, RDX, 8);
    let more = a.jcc(C::A);
    a.patch(more, next);
    // Only the first eight are left, some of which have been compared.
    a.imm(RDX, 0);
    here(a, vec![short]);
    a.alu_imm(Alu::Cmp, true, RDX, -8);
    let empty = a.jcc(C::E);
    // Cells have room for eight bytes. Those past the end are shifted out.
    a.load(RSI, Mem::at(RAX, data));
    a.alu_mem(Alu::Xor, true, RSI, Mem::at(RCX, data));
    a.mov(RCX, RDX);
    a.neg32(RCX);
    a.shl(RCX, 3);
    a.shift_cl(4, RSI);
    a.test(true, RSI, RSI);
    unequal.push(a.jcc(C::Ne));
    here(a, vec![empty]);
    a.pop(RSI);
    a.pop(RDX);
    answer(a, true);
    here(a, unequal);
    a.pop(RSI);
    a.pop(RDX);
    answer(a, false);
    here(a, elsewhere);
    a.pop(RDX);
    let compare = a.pos();
    call_rust(a, Address::of2(native::strict_equals));
    here(a, vec![no_string]);
    a.cmp_mem8_imm(Mem::at(RAX, KIND), Kind::BigInt as u8);
    no_popped.push(a.jcc(C::Ne));
    a.pop(RDX);
    let at = a.jmp();
    a.patch(at, compare);
    here(a, no_popped);
    a.pop(RDX);
    answer(a, false);
    // A number is equal to one in the other encoding only.
    here(a, vec![number]);
    a.test(true, RCX, NOT_CELL);
    no.push(a.jcc(C::E));
    a.push(RDX);
    a.mov(RDX, RAX);
    a.alu(Alu::And, true, RDX, RCX);
    a.alu(Alu::Cmp, true, RDX, TAG);
    a.pop(RDX);
    let doubles = a.jcc(C::B);
    here(a, no);
    answer(a, false);
    let at = a.pos();
    a.patch(doubles, at);
    let jump = a.jmp();
    a.patch(jump, compare);
    start
}

/// The code unit of the string in `rax` at `rcx`, which is inside it, in `rax`.
fn unit(a: &mut Asm) -> usize {
    let start = a.pos();
    let flag = |f: u16| (f as i32) << FLAGS_SHIFT;
    let data = opon_vm::string::STRING_DATA as i32;
    a.test_mem32_imm(Mem::at(RAX, KIND), flag(str_flag::ROPE));
    let rope = a.jcc(C::Ne);
    a.test_mem32_imm(Mem::at(RAX, KIND), flag(str_flag::SLICE));
    let flat = a.jcc(C::E);
    // The flat string it is a part of, and from where on.
    a.alu_mem(Alu::Add, false, RCX, Mem::at(RAX, data + 8));
    a.load(RAX, Mem::at(RAX, data));
    here(a, vec![flat]);
    a.test_mem32_imm(Mem::at(RAX, KIND), flag(str_flag::TWO_BYTE));
    let wide = a.jcc(C::Ne);
    a.load8(RAX, Mem::idx(RAX, RCX, 1, data));
    a.ret();
    here(a, vec![wide]);
    a.load_small(0xB7, RAX, Mem::idx(RAX, RCX, 2, data));
    a.ret();
    here(a, vec![rope]);
    call_rust(a, Address::of2(native::char_code_at));
    start
}

/// Steps the iterator in `rax` if it is one of a map, or else of a set, that has
/// a next entry right there. Leaves the address of what it gives in `rax`, a
/// value, or with 1 in `rcx` a key and a value. Leaves 0, with nothing done,
/// for everything else.
fn next_entry(a: &mut Asm, of_map: bool) -> usize {
    use opon_vm::builtins::collections::layout as at_table;
    let start = a.pos();
    let used = [RDX, RSI, RDI, R8];
    used.iter().for_each(|&r| a.push(r));
    let mut miss = Vec::new();
    let of_iterator = |offset: usize| Mem::at(RAX, offset as i32);
    let of_table = |offset: usize| Mem::at(RDX, offset as i32);
    a.imm(RDX, at_table::ops()[!of_map as usize] as u64);
    a.cmp_mem(RDX, of_iterator(at_table::OPS));
    miss.push(a.jcc(C::Ne));
    a.load32(RSI, of_iterator(at_table::KIND));
    a.alu_imm(Alu::Cmp, false, RSI, at_table::ENTRIES);
    a.setcc(C::E, RDI);
    a.alu(Alu::Cmp, false, RDI, RCX);
    miss.push(a.jcc(C::Ne));
    // Undefined when the iterator is done.
    a.load(RDX, of_iterator(at_table::TARGET));
    a.test(true, RDX, NOT_CELL);
    miss.push(a.jcc(C::Ne));
    a.load32(RDI, of_table(at_table::TABLE_EPOCH));
    a.cmp32_mem(RDI, of_iterator(at_table::EPOCH));
    miss.push(a.jcc(C::Ne));
    a.load(RDI, of_iterator(at_table::AT));
    a.load(R8, of_table(at_table::TABLE_FIRST));
    a.alu(Alu::Cmp, true, RDI, R8);
    a.cmov(C::B, RDI, R8);
    let next = a.pos();
    a.cmp_mem(RDI, of_table(at_table::TABLE_COUNT));
    miss.push(a.jcc(C::Ae));
    let size = if of_map {
        at_table::MAP_ENTRY
    } else {
        at_table::SET_ENTRY
    };
    // In 64 bits: a table may have 2^30 entries.
    a.imul_imm(R8, RDI, size as i32);
    a.alu_mem(Alu::Add, true, R8, of_table(at_table::TABLE_DATA));
    a.alu_imm(Alu::Add, true, RDI, 1);
    // Removed entries have no key.
    a.cmp_mem_imm(Mem::at(R8, 0), 0);
    let removed = a.jcc(C::E);
    a.patch(removed, next);
    a.store(of_iterator(at_table::AT), RDI);
    let serial = if of_map {
        at_table::SERIAL_IN_MAP
    } else {
        at_table::SERIAL_IN_SET
    };
    a.load(RDI, Mem::at(R8, serial as i32));
    a.alu_imm(Alu::Add, true, RDI, 1);
    a.store(of_iterator(at_table::SERIAL), RDI);
    a.mov(RAX, R8);
    let mut done = Vec::new();
    if of_map {
        a.alu_imm(Alu::Cmp, false, RSI, at_table::VALUES);
        done.push(a.jcc(C::Ne));
        a.alu_imm(Alu::Add, true, RAX, 8);
    }
    done.push(a.jmp());
    here(a, miss);
    a.imm(RAX, 0);
    here(a, done);
    used.iter().rev().for_each(|&r| a.pop(r));
    a.ret();
    start
}

/// The strings in `rax` and `rcx` joined, in `rax`, or 0 there if Rust has to do
/// it: the first free cell of its size is taken, but none is made.
fn concat(a: &mut Asm) -> usize {
    use opon_vm::string::{MAX_LENGTH, ROPE_MIN, string_header_bits};
    let start = a.pos();
    let data = opon_vm::string::STRING_DATA as i32;
    let flag = |f: u16| (f as i32) << FLAGS_SHIFT;
    a.push(RDX);
    a.push(RSI);
    let mut left = Vec::new();
    a.load32(RDX, Mem::at(RCX, STRING_LEN));
    a.test(false, RDX, RDX);
    left.push(a.jcc(C::E));
    a.load32(RSI, Mem::at(RAX, STRING_LEN));
    a.test(false, RSI, RSI);
    let right = a.jcc(C::E);
    a.alu(Alu::Add, false, RDX, RSI);
    a.alu_imm(Alu::Cmp, false, RDX, ROPE_MIN as i32);
    let short = a.jcc(C::B);
    let mut miss = Vec::new();
    a.alu_imm(Alu::Cmp, false, RDX, MAX_LENGTH as i32);
    miss.push(a.jcc(C::A));

    // A rope: its header, its length without a hash, and the two.
    a.push(RDI);
    a.load(RDI, Mem::at(RT, at::RT_CELLS_32 as i32));
    let mut miss_rope = Vec::new();
    let take = |a: &mut Asm, cell: u8, list: u8, spare: u8, miss: &mut Vec<usize>| {
        a.test(true, list, list);
        miss.push(a.jcc(C::E));
        a.load(cell, Mem::at(list, 0));
        a.test(true, cell, cell);
        miss.push(a.jcc(C::E));
        a.load(spare, Mem::at(cell, 8));
        a.store(Mem::at(list, 0), spare);
    };
    a.push(R8);
    take(a, RSI, RDI, R8, &mut miss_rope);
    a.store(Mem::at(RSI, 8), RDX);
    a.store(Mem::at(RSI, data), RAX);
    a.store(Mem::at(RSI, data + 8), RCX);
    // It has wide text if one of them has.
    a.load32(RDX, Mem::at(RAX, KIND));
    a.alu_mem(Alu::Or, false, RDX, Mem::at(RCX, KIND));
    a.alu_imm(Alu::And, false, RDX, flag(str_flag::TWO_BYTE));
    a.shl(RDX, 32);
    a.imm(R8, string_header_bits(str_flag::ROPE));
    a.alu(Alu::Or, true, RDX, R8);
    a.store(Mem::at(RSI, 0), RDX);
    a.mov(RAX, RSI);
    a.pop(R8);
    a.pop(RDI);
    a.pop(RSI);
    a.pop(RDX);
    a.ret();
    here(a, miss_rope);
    a.pop(R8);
    a.pop(RDI);
    miss.push(a.jmp());

    // A short text is copied, eight bytes at a time. Cells have room for what
    // is read past the ends, and the new one for what is written.
    here(a, vec![short]);
    let special = flag(str_flag::ROPE | str_flag::SLICE | str_flag::TWO_BYTE);
    a.test_mem32_imm(Mem::at(RAX, KIND), special);
    miss.push(a.jcc(C::Ne));
    a.test_mem32_imm(Mem::at(RCX, KIND), special);
    miss.push(a.jcc(C::Ne));
    a.push(RDI);
    a.push(R8);
    a.push(R9);
    let mut miss_short = Vec::new();
    // `rsi` has the length of the first, and `rdx` that of both.
    a.load(R9, Mem::at(RT, at::RT_CELLS_48 as i32));
    a.lea(RDI, Mem::at(RDX, 7));
    a.alu_imm(Alu::Cmp, true, RDI, 16);
    let large = a.jcc(C::A);
    a.load(R9, Mem::at(RT, at::RT_CELLS_32 as i32));
    here(a, vec![large]);
    take(a, RDI, R9, R8, &mut miss_short);
    a.store(Mem::at(RDI, 8), RDX);
    a.imm(R8, string_header_bits(0));
    a.store(Mem::at(RDI, 0), R8);
    // From the last eight bytes that start at a multiple of eight down.
    let copy = |a: &mut Asm, from: u8, count: u8, to: u8| {
        a.alu_imm(Alu::Sub, true, count, 1);
        a.alu_imm(Alu::And, true, count, -8);
        let next = a.pos();
        a.load(R8, Mem::idx(from, count, 1, data));
        a.store(Mem::idx(to, count, 1, data), R8);
        a.alu_imm(Alu::Sub, true, count, 8);
        let more = a.jcc(C::Ae);
        a.patch(more, next);
    };
    a.mov(R9, RSI);
    a.alu(Alu::Sub, true, RDX, RSI);
    copy(a, RAX, RSI, RDI);
    a.alu(Alu::Add, true, R9, RDI);
    copy(a, RCX, RDX, R9);
    a.mov(RAX, RDI);
    a.pop(R9);
    a.pop(R8);
    a.pop(RDI);
    a.pop(RSI);
    a.pop(RDX);
    a.ret();
    here(a, miss_short);
    a.pop(R9);
    a.pop(R8);
    a.pop(RDI);
    here(a, miss);
    a.imm(RAX, 0);
    here(a, left);
    a.pop(RSI);
    a.pop(RDX);
    a.ret();
    here(a, vec![right]);
    a.mov(RAX, RCX);
    a.pop(RSI);
    a.pop(RDX);
    a.ret();
    start
}

/// Leaves the address of the entry for the cell in `rax` and the key in `rcx`
/// in `rsi`, and the cell's shape in `rdx`. Adds jumps for when it is another's.
fn find(a: &mut Asm, miss: &mut Vec<usize>) {
    a.load32(RDX, Mem::at(RAX, 0));
    a.mov(RSI, RCX);
    a.shr(RSI, 4);
    a.push(RDI);
    a.imul32_imm(RDI, RDX, shared::SPREAD as i32);
    a.alu(Alu::Add, false, RSI, RDI);
    a.pop(RDI);
    a.alu_imm(Alu::And, false, RSI, shared::SIZE as i32 - 1);
    const _: () = assert!(size_of::<Entry>() == 32);
    a.shl(RSI, 5);
    a.alu_mem(Alu::Add, true, RSI, Mem::at(RT, at::RT_SHARED as i32));
    a.cmp32_mem(RDX, field(offset_of!(Entry, shape)));
    let other_shape = a.jcc(C::Ne);
    a.cmp_mem(RCX, field(offset_of!(Entry, key)));
    let found = a.jcc(C::E);
    here(a, vec![other_shape]);
    // The second place: the other one of the pair.
    let table = Mem::at(RT, at::RT_SHARED as i32);
    a.alu_mem(Alu::Sub, true, RSI, table);
    a.alu_imm(Alu::Xor, true, RSI, size_of::<Entry>() as i32);
    a.alu_mem(Alu::Add, true, RSI, table);
    a.cmp32_mem(RDX, field(offset_of!(Entry, shape)));
    miss.push(a.jcc(C::Ne));
    a.cmp_mem(RCX, field(offset_of!(Entry, key)));
    miss.push(a.jcc(C::Ne));
    here(a, vec![found]);
}
fn field(offset: usize) -> Mem {
    Mem::at(RSI, offset as i32)
}
fn need_epoch(a: &mut Asm, miss: &mut Vec<usize>) {
    a.load32(RCX, field(offset_of!(Entry, epoch)));
    a.cmp32_mem(RCX, Mem::at(RT, at::RT_EPOCH as i32));
    miss.push(a.jcc(C::Ne));
}

/// The property of the cell in `rax` with the key in `rcx`, or 0 in `rax` if
/// the table does not tell.
fn get(a: &mut Asm) -> usize {
    let start = a.pos();
    a.push(RDX);
    a.push(RSI);
    let mut miss = Vec::new();
    find(a, &mut miss);
    a.load(RDX, field(offset_of!(Entry, holder)));
    a.test(true, RDX, RDX);
    let own = a.jcc(C::E);
    need_epoch(a, &mut miss);
    a.mov(RAX, RDX);
    here(a, vec![own]);
    a.load32(RDX, field(offset_of!(Entry, how)));
    a.load32(RSI, field(offset_of!(Entry, offset)));
    a.alu_imm(Alu::Cmp, false, RDX, how::FAR as i32);
    let special = a.jcc(C::A);
    let inline = a.jcc(C::Ne);
    a.load(RAX, Mem::at(RAX, at::OBJECT_SLOTS as i32));
    here(a, vec![inline]);
    a.load(RAX, Mem::idx(RAX, RSI, 1, 0));
    let mut done = Vec::new();
    done.push(a.jmp());
    here(a, vec![special]);
    a.alu_imm(Alu::Cmp, false, RDX, how::ARRAY_LENGTH as i32);
    let string = a.jcc(C::B);
    let array = a.jcc(C::E);
    a.imm(RAX, Value::UNDEFINED.0);
    done.push(a.jmp());
    here(a, vec![string]);
    a.load32(RAX, Mem::at(RAX, STRING_LEN));
    a.alu(Alu::Or, true, RAX, TAG);
    done.push(a.jmp());
    here(a, vec![array]);
    a.load32(RAX, Mem::at(RAX, at::ARRAY_LENGTH as i32));
    // Longer arrays than an int32 can count.
    a.test(false, RAX, RAX);
    miss.push(a.jcc(C::L));
    a.alu(Alu::Or, true, RAX, TAG);
    done.push(a.jmp());
    here(a, miss);
    a.imm(RAX, 0);
    here(a, done);
    a.pop(RSI);
    a.pop(RDX);
    a.ret();
    start
}

/// As `get` or `put` at `stub`, for any value as key in `rcx`: strings that are
/// no interned names, and what is neither string nor symbol, are not found.
fn keyed(a: &mut Asm, stub: usize, writes: bool) -> usize {
    let start = a.pos();
    let mut miss = Vec::new();
    a.test(true, RCX, NOT_CELL);
    miss.push(a.jcc(C::Ne));
    a.test(true, RCX, RCX);
    miss.push(a.jcc(C::E));
    let check = |a: &mut Asm| {
        // Flat, interned and no index.
        a.push(RDX);
        a.load32(RDX, Mem::at(RCX, KIND));
        let mask = str_flag::INTERNED | str_flag::IS_INDEX | str_flag::SLICE | str_flag::ROPE;
        a.alu_imm(Alu::And, false, RDX, (mask as i32) << FLAGS_SHIFT | 0xFF);
        a.alu_imm(
            Alu::Cmp,
            false,
            RDX,
            (str_flag::INTERNED as i32) << FLAGS_SHIFT | Kind::String as i32,
        );
        a.pop(RDX);
    };
    check(a);
    let name = a.jcc(C::E);
    a.cmp_mem8_imm(Mem::at(RCX, KIND), Kind::Symbol as u8);
    let symbol = a.jcc(C::E);
    a.cmp_mem8_imm(Mem::at(RCX, KIND), Kind::String as u8);
    miss.push(a.jcc(C::Ne));
    // A string that was interned before refers to the one that is.
    a.test_mem32_imm(Mem::at(RCX, KIND), (str_flag::SLICE as i32) << FLAGS_SHIFT);
    miss.push(a.jcc(C::E));
    a.push(RDX);
    a.load32(RDX, Mem::at(RCX, STRING_LEN));
    a.load(RCX, Mem::at(RCX, opon_vm::string::STRING_DATA as i32));
    a.cmp32_mem(RDX, Mem::at(RCX, STRING_LEN));
    a.pop(RDX);
    miss.push(a.jcc(C::Ne));
    check(a);
    miss.push(a.jcc(C::Ne));
    here(a, vec![name, symbol]);
    if writes {
        a.alu_imm(Alu::Or, true, RCX, shared::WRITE as i32);
    }
    let at = a.jmp();
    a.patch(at, stub);
    here(a, miss);
    a.imm(RAX, 0);
    a.test(false, RAX, RAX);
    a.ret();
    start
}

/// Assigns `Runtime::native_value` to the property of the cell in `rax` with
/// the key in `rcx`, which has the bit `WRITE`. Leaves 0 in `rax`, and the
/// flags, if the table does not tell how.
fn put(a: &mut Asm) -> usize {
    let start = a.pos();
    a.push(RDX);
    a.push(RSI);
    let mut miss = Vec::new();
    find(a, &mut miss);
    a.load(RDX, field(offset_of!(Entry, holder)));
    a.test(true, RDX, RDX);
    let own = a.jcc(C::E);
    need_epoch(a, &mut miss);
    a.store32(Mem::at(RAX, 0), RDX);
    here(a, vec![own]);
    a.load32(RCX, field(offset_of!(Entry, offset)));
    a.cmp_mem32_imm(field(offset_of!(Entry, how)), how::FAR as i32);
    let inline = a.jcc(C::Ne);
    a.load(RAX, Mem::at(RAX, at::OBJECT_SLOTS as i32));
    here(a, vec![inline]);
    a.load(RDX, Mem::at(RT, at::RT_NATIVE_VALUE as i32));
    a.store(Mem::idx(RAX, RCX, 1, 0), RDX);
    a.imm(RAX, 1);
    let done = a.jmp();
    here(a, miss);
    a.imm(RAX, 0);
    here(a, vec![done]);
    a.pop(RSI);
    a.pop(RDX);
    a.test(false, RAX, RAX);
    a.ret();
    start
}
