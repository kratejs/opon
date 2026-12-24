//! The garbage-collected heap: non-moving mark-sweep over size-class blocks,
//! with conservative scanning of the native stack.
//!
//! A cell's memory is in a 64 KiB block of cells of one size, or on its own
//! when large. Marks are bits beside the cells, so clearing them is cheap.
//! Blocks are swept lazily, when an allocation needs one. Everything is swept
//! before the next mark phase, so while marking `kind != Free` means live,
//! which is what makes a guess from the stack checkable.

use crate::cell::{Cell, Kind};
use crate::value::Value;
use opon_syntax::names::FxBuild;
use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashSet};
use std::ptr::NonNull;

pub const BLOCK_SIZE: usize = 64 * 1024;
/// Blocks come from the system this many at a time: one call instead of many,
/// and none of the space that aligning each by itself would waste.
const CHUNK_BLOCKS: usize = 16;
pub(crate) const CHUNK: Layout =
    match Layout::from_size_align(BLOCK_SIZE * CHUNK_BLOCKS, BLOCK_SIZE) {
        Ok(layout) => layout,
        Err(_) => unreachable!(),
    };
/// Cell sizes are multiples of this, and at least this.
pub const GRANULE: usize = 16;
const MAX_CELLS: usize = BLOCK_SIZE / GRANULE;
const MAX_SMALL: usize = 32 << 10;
/// The least that is allocated between two collections. One of a small heap takes
/// some 25 us, less than the system needs to hand out as much memory.
const LEAST: usize = 128 << 10;
/// How the heap grows in a program with machine code, and in one without. The
/// interpreter makes garbage slowly, so a small heap costs it little.
const GROWTHS: [Growth; 2] = [
    Growth {
        share: 20,
        most: 8 << 20,
        most_if_small: 3 << 20,
    },
    Growth {
        share: 12,
        most: 2 << 20,
        most_if_small: 256 << 10,
    },
];
struct Growth {
    /// Marking may take one part in so many of the time.
    share: u64,
    /// A heap smaller than this may grow up to it, a larger one to twice its
    /// size.
    most: usize,
    /// What may be allocated at most when next to nothing is live. More than
    /// fits into a processor's cache makes nothing faster, so this is enough
    /// even if the collections take their time.
    most_if_small: usize,
}

/// Sizes of the block classes, chosen for at most ~20% internal waste.
/// The last ones are such that two to six fit into a block. Lists of a thousand
/// values are common, and the C library would return the memory of each one that
/// dies to the system.
const CLASS_SIZES: [usize; 33] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 2032, 2720, 3264, 4080, 5440, 8160, 10816, 12992, 16240, 21648, 32480,
];
pub const CLASS_COUNT: usize = CLASS_SIZES.len();

/// Maps `size.div_ceil(GRANULE)` to a class.
const CLASS_OF: [u8; MAX_SMALL / GRANULE + 1] = {
    let mut table = [0u8; MAX_SMALL / GRANULE + 1];
    let mut granules = 0;
    let mut class = 0;
    while granules <= MAX_SMALL / GRANULE {
        while class < CLASS_COUNT - 1 && CLASS_SIZES[class] < granules * GRANULE {
            class += 1;
        }
        table[granules] = class as u8;
        granules += 1;
    }
    table
};
/// The largest size served from blocks.
const MAX_BLOCK_CELL: usize = CLASS_SIZES[CLASS_COUNT - 1];

#[repr(C)]
struct Block {
    heap: *mut Heap,
    marks: [u64; MAX_CELLS / 64],
    cell_size: u32,
    /// What to multiply by instead of dividing by the cell size: see `index_of`.
    inverse: u32,
    /// Cells made so far. There may be room for more: see `grow_block`.
    cell_count: u32,
    class: u16,
    /// Dead cells have not been freed since the last mark phase.
    needs_sweep: bool,
    /// Some cell here was made for a kind that has something to drop. Blocks
    /// of plain objects need no visit to each dead one.
    owns_data: bool,
    /// Cells that are not free, if `untouched`.
    live: u32,
    /// No cell of it has been handed out since `live` was counted.
    untouched: bool,
}

impl Block {
    /// The words of `marks` that its cells use.
    #[inline(always)]
    fn marks_in_use(&mut self) -> &mut [u64] {
        &mut self.marks[..(self.cell_count as usize).div_ceil(64)]
    }
}

/// Which cell of a block `offset` bytes after its start is in. This is the hot
/// step of marking, and a division takes long. For offsets within a block, the
/// rounded up inverse is exact.
#[inline(always)]
fn index_of(block: &Block, offset: usize) -> usize {
    (((offset - BLOCK_HEADER) as u64 * block.inverse as u64) >> 32) as usize
}
const _: () = assert!((BLOCK_SIZE - BLOCK_HEADER) / MAX_BLOCK_CELL == 2);
const fn inverse(size: usize) -> u32 {
    (1u64 << 32).div_ceil(size as u64) as u32
}
const _: () = {
    let mut class = 0;
    while class < CLASS_COUNT {
        let size = CLASS_SIZES[class];
        let mut index = 1;
        while index * size <= BLOCK_SIZE {
            // The last byte before each cell, and its first.
            let (first, by) = ((index * size) as u64, inverse(size) as u64);
            assert!((first * by) >> 32 == index as u64);
            assert!(((first - 1) * by) >> 32 == index as u64 - 1);
            index += 1;
        }
        class += 1;
    }
};

const BLOCK_HEADER: usize = size_of::<Block>().next_multiple_of(GRANULE);

/// A free cell. `kind` is `Free` and the second word links the list.
#[repr(C)]
struct FreeCell {
    header: Cell,
    next: *mut FreeCell,
}

struct Large {
    layout: Layout,
    /// Bytes in use. The rest is room to grow into, which costs nothing before
    /// it is touched.
    used: usize,
    marked: bool,
    /// Refers to nothing, so that marking it takes no time.
    leaf: bool,
}

/// Dropping, by cell kind.
pub trait CellOps {
    /// Whether [`CellOps::drop_cell`] must run when a cell of this kind dies.
    fn needs_drop(kind: Kind) -> bool;
    /// Releases what the cell owns outside the heap.
    ///
    /// # Safety
    /// `cell` is dead and is not used again. Other dead cells it refers to may
    /// be gone already.
    unsafe fn drop_cell(cell: NonNull<Cell>);
}

/// Must not move once it has allocated: blocks point back at it.
pub struct Heap {
    /// The pointer that all others to the heap are derived from. For blocks: one
    /// taken from a passing `&mut self` would not stay valid.
    pub(crate) origin: *mut Heap,
    free: [*mut FreeCell; CLASS_COUNT],
    blocks: [Vec<NonNull<Block>>; CLASS_COUNT],
    /// Per class: blocks before this index have been swept.
    sweep_at: [usize; CLASS_COUNT],
    /// Per class: the block that has room for more cells than it counts.
    growing: [Option<NonNull<Block>>; CLASS_COUNT],
    /// Every block's address, for checking guesses.
    block_set: HashSet<usize, FxBuild>,
    block_range: (usize, usize),
    empty_blocks: Vec<NonNull<Block>>,
    chunks: Vec<NonNull<u8>>,
    /// Blocks of chunks that hold no memory, or only what the allocator gave.
    spare: Vec<NonNull<Block>>,
    large: BTreeMap<usize, Large>,
    /// Where large cells have been so far: most guesses are not even near.
    large_range: (usize, usize),
    /// Bytes held by cells, plus what they report as external.
    pub(crate) bytes: usize,
    /// What to leave out of `bytes` when asking whether it is time to collect:
    /// a part of large new buffers, as they take no memory before they are used.
    unused: usize,
    /// The part of `bytes` that the last collection had to look at.
    traced: usize,
    /// How much of that was lists of numbers and the like, which takes little
    /// time.
    numbers: usize,
    /// What new large cells that refer to nothing have taken since the last
    /// collection: long texts, above all. One that grows is not counted, as
    /// nothing of it can be freed.
    texts: usize,
    /// Collect when `bytes` passes this.
    pub(crate) threshold: usize,
    min_threshold: usize,
    /// For tests: how many bytes are allocated between collections, or 0.
    every: usize,
    /// Between `start` and `finish`.
    marking: bool,
    /// Something has been compiled.
    pub(crate) machine_code: bool,
    /// What may be allocated between the last collection and the next.
    budget: usize,
    /// How much may be kept in empty blocks.
    held: usize,
    /// The fewest blocks that were empty at the end of a cycle, since blocks were
    /// last given back for it, and over how many cycles.
    idle: (usize, u32),
    /// What the last measurement asked for as budget.
    wanted: usize,
    /// `bytes` after the last collection, and when that ended.
    after: usize,
    ended: Option<u64>,
    pub(crate) limit: usize,
    /// Set when an allocation passed `limit`; the interpreter turns it into a
    /// catchable error at its next check.
    pub(crate) over_limit: bool,
    pub(crate) stress: u32,
    stress_count: u32,
    mark_stack: Vec<NonNull<Cell>>,
    pub(crate) collections: u64,
    drop_cell: unsafe fn(NonNull<Cell>),
    needs_drop: fn(Kind) -> bool,
}

/// How long marking took.
#[derive(Clone, Copy)]
pub(crate) struct Marking {
    began: u64,
    ended: u64,
    took: u64,
    /// The size of the heap before.
    bytes: usize,
}

/// Rows of `width` words, of which the first `used` are values. Those of a
/// plain list have one.
struct List {
    at: NonNull<Value>,
    rows: usize,
    width: usize,
    used: usize,
}

pub struct Marker {
    began: Option<u64>,
    /// Time that does not count as marking: see `not_marking_since`.
    other: u64,
    /// Cells to mark and look at. The same one may be there more than once.
    stack: Vec<NonNull<Cell>>,
    /// What is left of long lists, whose values go onto the stack bit by bit.
    lists: Vec<List>,
    /// Cells that are marked, but have not been looked at.
    fresh: Vec<NonNull<Cell>>,
    heap: *const Heap,
    /// Cells to look at again once marking is done, because something in them
    /// is weak.
    pub(crate) weak: Vec<NonNull<Cell>>,
    /// Small parts of large texts that nothing has marked yet.
    pub(crate) slices: Vec<crate::string::JsString>,
    /// Memory outside the heap that marked cells own.
    pub external: usize,
    /// The part of it that refers to nothing, such as the bytes of buffers.
    pub leaf: usize,
    /// Bytes of long lists in which there was nothing to mark.
    numbers: usize,
    /// The number of this collection, counted from one: for things that many
    /// cells share and that need to be looked at only once.
    pub round: usize,
}

impl Heap {
    pub fn new<Ops: CellOps>() -> Heap {
        let min_threshold = LEAST;
        Heap {
            origin: std::ptr::null_mut(),
            free: [std::ptr::null_mut(); CLASS_COUNT],
            blocks: std::array::from_fn(|_| Vec::new()),
            sweep_at: [0; CLASS_COUNT],
            growing: [None; CLASS_COUNT],
            block_set: HashSet::default(),
            block_range: (usize::MAX, 0),
            empty_blocks: Vec::new(),
            chunks: Vec::new(),
            spare: Vec::new(),
            large: BTreeMap::new(),
            large_range: (usize::MAX, 0),
            bytes: 0,
            unused: 0,
            traced: 0,
            numbers: 0,
            texts: 0,
            threshold: min_threshold,
            min_threshold,
            every: 0,
            marking: false,
            machine_code: false,
            budget: min_threshold,
            held: 0,
            idle: (usize::MAX, 0),
            wanted: min_threshold,
            after: 0,
            ended: time(),
            limit: usize::MAX,
            over_limit: false,
            stress: 0,
            stress_count: 0,
            mark_stack: Vec::new(),
            collections: 0,
            drop_cell: Ops::drop_cell,
            needs_drop: Ops::needs_drop,
        }
    }

    /// Takes a cell from the free list. `None` means the slow path must run,
    /// which is also where collections happen.
    ///
    /// The memory past the first word is garbage. The header is written here
    /// so the cell is never seen half made; the caller fills in the rest
    /// before it allocates again.
    #[inline(always)]
    pub fn try_alloc(&mut self, size: usize, header: Cell) -> Option<NonNull<Cell>> {
        if size > MAX_BLOCK_CELL {
            return None;
        }
        let class = CLASS_OF[size.div_ceil(GRANULE)] as usize;
        let cell = NonNull::new(self.free[class])?;
        // SAFETY: a cell on the free list is ours and at least 16 bytes.
        unsafe {
            self.free[class] = (*cell.as_ptr()).next;
            let cell = cell.cast::<Cell>();
            cell.write(header);
            // Mostly known when this is compiled.
            if crate::runtime::needs_drop(header.kind) {
                let block = (cell.as_ptr() as usize & !(BLOCK_SIZE - 1)) as *mut Block;
                (*block).owns_data = true;
            }
            Some(cell)
        }
    }

    /// Where the free list for cells of a size starts, for compiled code: the
    /// second word of a free cell links to the next. The heap does not move.
    pub fn free_list(&self, size: usize) -> Option<*const u8> {
        if self.stress != 0 {
            return None; // Every allocation has to be counted.
        }
        let class = *CLASS_OF.get(size.div_ceil(GRANULE))?;
        Some(&raw const self.free[class as usize] as *const u8)
    }

    /// Allocates without ever collecting.
    #[inline(always)]
    pub fn alloc_no_gc(&mut self, size: usize, header: Cell) -> NonNull<Cell> {
        match self.try_alloc(size, header) {
            Some(cell) => cell,
            None => self.alloc_slow(size, header),
        }
    }

    /// The heap a cell was allocated in.
    ///
    /// # Safety
    /// `cell` is live and not a large cell.
    pub unsafe fn of_small_cell(cell: NonNull<Cell>) -> *mut Heap {
        // SAFETY: small cells are inside a block.
        unsafe { (*((cell.as_ptr() as usize & !(BLOCK_SIZE - 1)) as *const Block)).heap }
    }

    pub fn wants_collection(&mut self, size: usize) -> bool {
        if self.stress != 0 {
            self.stress_count += 1;
            if self.stress_count >= self.stress {
                self.stress_count = 0;
                return true;
            }
        }
        let bytes = self.bytes.saturating_sub(self.unused);
        bytes >= self.threshold
            || size > MAX_BLOCK_CELL && bytes.saturating_add(size) > self.threshold
    }

    /// Allocates after `try_alloc` failed: sweeps or adds a block.
    #[cold]
    #[inline(never)]
    pub fn alloc_slow(&mut self, size: usize, header: Cell) -> NonNull<Cell> {
        if size > MAX_BLOCK_CELL {
            return self.alloc_large(size, header);
        }
        let class = CLASS_OF[size.div_ceil(GRANULE)] as usize;
        while self.free[class].is_null() {
            if self.sweep_at[class] < self.blocks[class].len() {
                let block = self.blocks[class][self.sweep_at[class]];
                self.sweep_at[class] += 1;
                if self.marking {
                    self.hand_out_free(block);
                } else {
                    self.sweep_block(block, true);
                }
            } else if let Some(block) = self.growing[class] {
                self.grow_block(block);
            } else {
                self.add_block(class);
            }
        }
        self.try_alloc(size, header)
            .expect("the free list was just filled")
    }

    /// Allocates a cell that uses `size` bytes for now and has `room` to grow into,
    /// which costs only addresses until it is touched. Returns how large it is:
    /// less if the system does not give that much. Never collects.
    pub fn alloc_with_room(
        &mut self,
        size: usize,
        room: usize,
        header: Cell,
    ) -> (NonNull<Cell>, usize) {
        if room <= MAX_BLOCK_CELL {
            return (self.alloc_no_gc(room, header), room);
        }
        match self.try_alloc_large(size, room, header) {
            Some(cell) => (cell, room),
            None => (self.alloc_no_gc(size, header), size),
        }
    }

    /// Gives back the pages of a large cell past its first `size` bytes, if they
    /// have been used and are many. They read as zeros afterwards, or as before.
    pub(crate) fn trim_tail(&mut self, cell: NonNull<Cell>, size: usize) {
        /// Less is not worth a system call.
        const MANY: usize = 64 << 10;
        let Some(large) = self.large.get_mut(&(cell.as_ptr() as usize)) else {
            return;
        };
        if large.used < size + MANY {
            // What it grew by is in use again.
            large.used = large.used.max(size);
            return;
        }
        #[cfg(unix)]
        {
            const PAGE: usize = 16 << 10;
            let start = (cell.as_ptr() as usize + size).next_multiple_of(PAGE);
            let end = (cell.as_ptr() as usize + large.layout.size()) & !(PAGE - 1);
            if start < end {
                // SAFETY: whole pages inside the cell, whose contents may go.
                unsafe {
                    libc::madvise(start as *mut libc::c_void, end - start, libc::MADV_DONTNEED);
                }
            }
            large.used = size;
        }
    }

    /// Says that a cell from `alloc_with_room` uses `size` bytes from now on.
    pub fn use_room(&mut self, cell: NonNull<Cell>, size: usize) {
        if let Some(large) = self.large.get_mut(&(cell.as_ptr() as usize)) {
            let more = size - large.used;
            large.used = size;
            self.add_bytes(more);
        }
    }

    fn alloc_large(&mut self, size: usize, header: Cell) -> NonNull<Cell> {
        self.try_alloc_large(size, size, header).unwrap_or_else(|| {
            let layout = Layout::from_size_align(size, GRANULE).unwrap();
            std::alloc::handle_alloc_error(layout)
        })
    }

    /// A cell on its own with `room` bytes, `used` of which count as used.
    fn try_alloc_large(
        &mut self,
        used: usize,
        room: usize,
        mut header: Cell,
    ) -> Option<NonNull<Cell>> {
        header.gc = GC_LARGE;
        let layout = Layout::from_size_align(room.next_multiple_of(GRANULE), GRANULE).ok()?;
        // SAFETY: the size is not zero.
        let cell = NonNull::new(unsafe { alloc(layout) } as *mut Cell)?;
        // SAFETY: fresh memory of sufficient size.
        unsafe { cell.write(header) };
        let addr = cell.as_ptr() as usize;
        self.large_range.0 = self.large_range.0.min(addr);
        self.large_range.1 = self.large_range.1.max(addr + layout.size());
        let leaf = matches!(header.kind, Kind::String | Kind::BigInt);
        self.texts += if leaf { used } else { 0 };
        self.large.insert(
            addr,
            Large {
                layout,
                used,
                marked: false,
                leaf,
            },
        );
        self.add_bytes(used);
        Some(cell)
    }

    fn add_block(&mut self, class: usize) {
        let block = self.empty_blocks.pop().unwrap_or_else(|| {
            let block = self.fresh_block();
            let addr = block.as_ptr() as usize;
            self.block_set.insert(addr);
            self.block_range.0 = self.block_range.0.min(addr);
            self.block_range.1 = self.block_range.1.max(addr + BLOCK_SIZE);
            block
        });
        // SAFETY: the block is ours.
        unsafe {
            block.write(Block {
                heap: self.origin,
                marks: [0; MAX_CELLS / 64],
                cell_size: CLASS_SIZES[class] as u32,
                inverse: inverse(CLASS_SIZES[class]),
                cell_count: 0,
                class: class as u16,
                needs_sweep: false,
                owns_data: false,
                live: 0,
                untouched: false,
            });
        }
        self.blocks[class].push(block);
        self.sweep_at[class] = self.blocks[class].len();
        self.grow_block(block);
    }

    /// Makes more cells in a block: at first a page of them, then as many as
    /// there are. A small program uses few cells of many sizes, and touching
    /// all of every block takes longer than running it.
    fn grow_block(&mut self, block: NonNull<Block>) {
        const PAGE: usize = 4096;
        // SAFETY: the block is ours and has room for the cells that are made.
        unsafe {
            let b = &mut *block.as_ptr();
            let (class, size) = (b.class as usize, b.cell_size as usize);
            let (from, room) = (b.cell_count as usize, (BLOCK_SIZE - BLOCK_HEADER) / size);
            let end =
                (BLOCK_HEADER + from * size).next_multiple_of(PAGE) * if from == 0 { 1 } else { 2 };
            let to = ((end - BLOCK_HEADER) / size).clamp(from + 1, room);
            for i in (from..to).rev() {
                let cell = cell_at(block, i, size) as *mut FreeCell;
                cell.write(FreeCell {
                    header: FREE,
                    next: self.free[class],
                });
                self.free[class] = cell;
            }
            b.cell_count = to as u32;
            b.untouched = false;
            self.growing[class] = (to < room).then_some(block);
            // Free cells count as used as soon as they can be handed out,
            // which keeps the fast path free of accounting.
            self.add_bytes((to - from) * size);
        }
    }

    /// Frees the unmarked cells of a block, onto the free list if `hand_out`.
    fn sweep_block(&mut self, block: NonNull<Block>, hand_out: bool) {
        // SAFETY: the block is ours; an unmarked cell that is not free is dead.
        unsafe {
            let b = &mut *block.as_ptr();
            // What `sweep_all` has freed waits to be handed out.
            if !b.needs_sweep && !(hand_out && b.untouched) {
                return;
            }
            b.needs_sweep = false;
            let (size, count) = (b.cell_size as usize, b.cell_count as usize);
            let class = b.class as usize;
            let owns_data = b.owns_data;
            let mut list = self.free[class];
            let mut live = 0;
            for i in (0..count).rev() {
                if b.marks[i / 64] >> (i % 64) & 1 != 0 {
                    live += 1;
                    continue;
                }
                let cell = cell_at(block, i, size);
                if owns_data && (self.needs_drop)((*cell).kind) {
                    (self.drop_cell)(NonNull::new_unchecked(cell));
                }
                let cell = cell as *mut FreeCell;
                cell.write(FreeCell {
                    header: FREE,
                    next: list,
                });
                list = cell;
            }
            (b.live, b.untouched) = (live, !hand_out);
            if hand_out {
                self.free[class] = list;
                self.add_bytes((count - live as usize) * size);
            }
        }
    }

    /// Puts the free cells of a block onto the free list while marks are being
    /// made, which say nothing about what is dead then. Everything dead has been
    /// freed before.
    fn hand_out_free(&mut self, block: NonNull<Block>) {
        // SAFETY: the block is ours, and none of its cells is on a free list:
        // those are empty when marking starts, and each block has one turn.
        unsafe {
            let b = &mut *block.as_ptr();
            b.untouched = false;
            let class = b.class as usize;
            for i in (0..b.cell_count as usize).rev() {
                let cell = cell_at(block, i, b.cell_size as usize);
                if (*cell).kind == Kind::Free {
                    let cell = cell as *mut FreeCell;
                    (*cell).next = self.free[class];
                    self.free[class] = cell;
                }
            }
        }
    }

    /// Drops what the cells of a block without live ones own, and leaves the
    /// block without cells: guesses must not find the dead ones.
    fn drop_all(&mut self, block: NonNull<Block>) {
        // SAFETY: the block is ours; every cell is dead or free.
        unsafe {
            let (size, count) = {
                let b = block.as_ref();
                (b.cell_size as usize, b.cell_count as usize)
            };
            let dead = if block.as_ref().owns_data { count } else { 0 };
            for i in 0..dead {
                let cell = cell_at(block, i, size);
                if (self.needs_drop)((*cell).kind) {
                    (self.drop_cell)(NonNull::new_unchecked(cell));
                }
            }
            (*block.as_ptr()).cell_count = 0;
        }
    }

    /// Frees everything that the last collection found dead, which otherwise
    /// happens bit by bit. What it frees is not handed out before the next
    /// collection. Blocks without anything dead are left as they are.
    pub(crate) fn sweep_all(&mut self) {
        for class in 0..CLASS_COUNT {
            for at in self.sweep_at[class]..self.blocks[class].len() {
                let block = self.blocks[class][at];
                // SAFETY: the block is ours.
                if unsafe { !(*block.as_ptr()).untouched } {
                    self.sweep_block(block, false);
                }
            }
        }
    }

    /// Records memory that a cell owns outside the heap.
    #[inline]
    pub fn add_bytes(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.limit {
            self.over_limit = true;
        }
    }

    /// Notes a new buffer whose memory came from the system for it alone.
    pub(crate) fn note_unused(&mut self, bytes: usize) {
        self.unused = self.unused.saturating_add(bytes / 4 * 3);
    }

    #[inline]
    pub fn sub_bytes(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }

    pub(crate) fn collect_every(&mut self, bytes: usize) {
        self.every = bytes;
        self.threshold = bytes;
    }
    pub fn set_min_threshold(&mut self, bytes: usize) {
        self.min_threshold = bytes;
        self.threshold = bytes.max(self.bytes);
    }

    // --- Collection -------------------------------------------------------

    /// Starts a mark phase. The caller marks the roots, calls
    /// [`Marker::drain`], deals with weak cells and calls [`Heap::finish`].
    pub fn start(&mut self) -> Marker {
        // Guesses are checked against `kind`, so no dead cell may linger.
        self.sweep_all();
        self.idle = (self.idle.0.min(self.empty_blocks.len()), self.idle.1 + 1);
        // Marking can allocate: see `hand_out_free`.
        self.marking = true;
        self.free = [std::ptr::null_mut(); CLASS_COUNT];
        self.sweep_at = [0; CLASS_COUNT];
        let began = time();
        for blocks in &self.blocks {
            for block in blocks {
                // SAFETY: the block is ours.
                unsafe { (*block.as_ptr()).marks_in_use().fill(0) };
            }
        }
        for large in self.large.values_mut() {
            large.marked = false;
        }
        Marker {
            began,
            other: 0,
            stack: std::mem::take(&mut self.mark_stack),
            lists: Vec::new(),
            fresh: Vec::new(),
            heap: self,
            weak: Vec::new(),
            slices: Vec::new(),
            external: 0,
            leaf: 0,
            numbers: 0,
            round: self.collections as usize + 1,
        }
    }

    pub fn finish(&mut self, marker: Marker) {
        debug_assert!(marker.stack.is_empty() && marker.lists.is_empty());
        self.mark_stack = marker.stack;
        self.mark_stack.shrink_to(1 << 10);
        self.collections += 1;
        self.marking = false;
        self.unused = 0;
        self.bytes = marker.external;
        let mut leaves = marker.leaf;
        let mut dead = Vec::new();
        for (&addr, large) in &self.large {
            if large.marked {
                self.bytes += large.used;
                leaves += if large.leaf { large.used } else { 0 };
            } else {
                dead.push(addr);
            }
        }
        for addr in dead {
            let large = self.large.remove(&addr).unwrap();
            // SAFETY: unmarked, so dead; allocated with this layout.
            unsafe {
                let cell = NonNull::new_unchecked(addr as *mut Cell);
                if (self.needs_drop)(cell.as_ref().kind) {
                    (self.drop_cell)(cell);
                }
                dealloc(addr as *mut u8, large.layout);
            }
        }
        self.free = [std::ptr::null_mut(); CLASS_COUNT];
        self.sweep_at = [0; CLASS_COUNT];
        for class in 0..CLASS_COUNT {
            let mut blocks = std::mem::take(&mut self.blocks[class]);
            blocks.retain(|&block| {
                // SAFETY: the block is ours.
                let b = unsafe { &mut *block.as_ptr() };
                b.needs_sweep = true;
                let marked: u32 = b.marks_in_use().iter().map(|w| w.count_ones()).sum();
                // It may have dead cells unless as many live as there were.
                b.untouched &= marked == b.live;
                self.bytes += marked as usize * b.cell_size as usize;
                if marked == 0 {
                    // Release its cells now and let any class reuse it.
                    self.growing[class].take_if(|g| *g == block);
                    self.drop_all(block);
                    self.empty_blocks.push(block);
                    return false;
                }
                true
            });
            self.blocks[class] = blocks;
        }
        self.traced = self.bytes.saturating_sub(leaves);
        self.numbers = marker.numbers.min(self.traced);
    }

    /// Gives memory back that will not be needed soon. The rest stays: to return
    /// a block and get it again takes longer than to fill it with cells. So this
    /// follows the budget down slowly, and leaves small amounts alone.
    fn release_empty(&mut self) -> bool {
        const LITTLE: usize = 1 << 20;
        self.held = self.budget.max(self.held - self.held / 16).max(LITTLE);
        let mut keep = self.held.min(self.limit) / BLOCK_SIZE;
        // What stayed empty for some whole cycles will not be missed, but for a
        // little that may be.
        const CYCLES: u32 = 4;
        if self.idle.1 >= CYCLES {
            let idle = self.idle.0.saturating_sub(1);
            keep = keep.min(self.empty_blocks.len().saturating_sub(idle));
            self.idle = (usize::MAX, 0);
        }
        if self.empty_blocks.len() <= keep {
            return false;
        }
        while self.empty_blocks.len() > keep {
            let block = self.empty_blocks.pop().unwrap();
            self.release_block(block);
        }
        self.release_chunks();
        true
    }

    /// Decides when to collect next, at the end of a collection.
    ///
    /// Collections should be as frequent as they can be without taking much of
    /// the time: a program that makes garbage slowly needs no large heap. Only
    /// marking counts. To free what is dead takes the same time in the end,
    /// however often it is done.
    pub(crate) fn set_threshold(&mut self, marking: Option<Marking>) {
        self.over_limit = self.bytes > self.limit;
        let growth = &GROWTHS[!self.machine_code as usize];
        // Where most is long texts or lists of numbers, collections cost little, and
        // the memory that they free is used again at once, while it is still in
        // the processor's cache. So few of those should wait, also if marking
        // takes a larger part of the time. That is so where they are large.
        let texts = std::mem::take(&mut self.texts) > self.budget / 2;
        let is_light = texts || self.numbers > (self.traced / 2).max(LEAST);
        let small = if is_light {
            (self.traced - self.numbers)
                .saturating_mul(4)
                .saturating_add(self.numbers / 2 * 3)
                .saturating_add((growth.most_if_small >> texts as u32).min(512 << 10))
        } else {
            (self.traced.saturating_mul(4)).saturating_add(growth.most_if_small)
        };
        // A heap that is as large as it was before keeps on making garbage, all of
        // which waits. One that grows gains nothing from looking earlier, and in a
        // large one it takes too long.
        const LARGE: usize = 4 << 20;
        let is_steady = match (self.ended, &marking) {
            (Some(ended), Some(marking)) if !self.machine_code && self.traced < LARGE => {
                let new = marking.bytes.saturating_sub(self.after);
                let ran = marking.began.saturating_sub(ended);
                self.bytes.saturating_sub(self.after) < new / 8 && marking.took < ran / 3
            }
            _ => false,
        };
        let most = growth
            .most
            .saturating_sub(self.bytes)
            .min(small)
            .max(if is_steady {
                self.traced / 5 * 4
            } else {
                self.traced
            });
        let wanted = match (self.ended, marking) {
            (Some(ended), Some(marking)) => {
                // Allocated so far, times what the next stretch of the program
                // has to be longer than the last.
                let ran = marking.began.saturating_sub(ended).max(1);
                let factor = (marking.took * growth.share) as f64 / ran as f64;
                (marking.bytes.saturating_sub(self.after) as f64 * factor) as usize
            }
            _ => most / 2,
        };
        // A single measurement can be far off, as anything may come between. So
        // two have to agree before the heap grows, and it shrinks in steps.
        let agreed = wanted.min(std::mem::replace(&mut self.wanted, wanted));
        let least = self.min_threshold.max(self.traced / 8);
        // Small heaps are kept small even if marking takes a larger part of the
        // time, but not more than this many times larger.
        const TOO_LARGE: usize = 8;
        let too_large = if is_light { 4 * TOO_LARGE } else { TOO_LARGE };
        let most = most.max(least).max((agreed / too_large).min(growth.most));
        self.budget = agreed
            .clamp(self.budget / 4 * 3, self.budget.saturating_mul(2))
            .clamp(least, most);
        self.threshold = self.bytes.saturating_add(self.budget);
        let released = self.release_empty();
        // The clock takes some time as well.
        let now = marking.filter(|_| !released).map(|m| m.ended);
        (self.after, self.ended) = (self.bytes, now.or_else(time));
        if self.limit != usize::MAX {
            // Near the limit, collect early instead of failing.
            let room = self.limit.saturating_sub(self.bytes) / 2;
            self.threshold = self.threshold.min(self.bytes + room.max(BLOCK_SIZE));
        }
        if self.every != 0 {
            self.threshold = self.bytes + self.every;
        }
    }

    /// Memory for a block: one that was given back, or the next of a chunk.
    fn fresh_block(&mut self) -> NonNull<Block> {
        if self.spare.is_empty() {
            // SAFETY: the size is not zero.
            let chunk = NonNull::new(unsafe { alloc(CHUNK) })
                .unwrap_or_else(|| std::alloc::handle_alloc_error(CHUNK));
            self.chunks.push(chunk);
            self.split_chunk(chunk);
        }
        self.spare.pop().expect("just filled")
    }
    fn split_chunk(&mut self, chunk: NonNull<u8>) {
        // The first is used first.
        self.spare.extend((0..CHUNK_BLOCKS).rev().map(|i| {
            // SAFETY: inside the chunk.
            unsafe { chunk.add(i * BLOCK_SIZE) }.cast::<Block>()
        }));
    }
    /// Gives a new heap a chunk that it uses but does not free.
    ///
    /// # Safety
    /// `chunk` has the layout `CHUNK`, is used by nobody else and outlives the
    /// heap.
    pub(crate) unsafe fn lend_chunk(&mut self, chunk: NonNull<u8>) {
        self.split_chunk(chunk);
    }

    /// Gives an empty block's memory back, but keeps its place.
    fn release_block(&mut self, block: NonNull<Block>) {
        self.block_set.remove(&(block.as_ptr() as usize));
        // SAFETY: nothing uses the block's memory, whose contents may go.
        #[cfg(unix)]
        unsafe {
            libc::madvise(
                block.as_ptr() as *mut libc::c_void,
                BLOCK_SIZE,
                libc::MADV_DONTNEED,
            );
        }
        self.spare.push(block);
    }

    /// Gives back chunks none of whose blocks is in use.
    fn release_chunks(&mut self) {
        if self.spare.len() < CHUNK_BLOCKS * 2 {
            return;
        }
        let of = |block: &NonNull<Block>, chunk: usize| {
            (block.as_ptr() as usize).wrapping_sub(chunk) < CHUNK.size()
        };
        let mut chunks = std::mem::take(&mut self.chunks);
        chunks.retain(|&chunk| {
            let base = chunk.as_ptr() as usize;
            if self.spare.iter().filter(|b| of(b, base)).count() < CHUNK_BLOCKS {
                return true;
            }
            self.spare.retain(|b| !of(b, base));
            // SAFETY: allocated with this layout; every block of it was spare.
            unsafe { dealloc(chunk.as_ptr(), CHUNK) };
            false
        });
        self.chunks = chunks;
    }

    /// The live cell that contains `addr`, if there is one.
    fn find_cell(&self, addr: usize) -> Option<NonNull<Cell>> {
        if addr >= self.block_range.0 && addr < self.block_range.1 {
            let base = addr & !(BLOCK_SIZE - 1);
            if self.block_set.contains(&base) {
                let offset = addr - base;
                if offset < BLOCK_HEADER {
                    return None;
                }
                // SAFETY: `base` is one of our blocks. An empty block
                // counts no cells, so its stale ones are not found.
                unsafe {
                    let block = &*(base as *const Block);
                    let index = index_of(block, offset);
                    if index >= block.cell_count as usize {
                        return None;
                    }
                    let cell = cell_at(
                        NonNull::new_unchecked(base as *mut Block),
                        index,
                        block.cell_size as usize,
                    );
                    return ((*cell).kind != Kind::Free).then(|| NonNull::new_unchecked(cell));
                }
            }
        }
        if addr < self.large_range.0 || addr >= self.large_range.1 {
            return None;
        }
        let (&start, large) = self.large.range(..=addr).next_back()?;
        (addr < start + large.layout.size()).then(|| NonNull::new(start as *mut Cell).unwrap())
    }

    /// Calls `f` with every cell and its size, after freeing what the last
    /// collection found dead.
    pub(crate) fn for_each_cell(&mut self, f: &mut dyn FnMut(NonNull<Cell>, usize)) {
        self.sweep_all();
        for &block in self.blocks.iter().flatten() {
            // SAFETY: the block is ours and holds `cell_count` cells.
            unsafe {
                let (size, count) = (
                    (*block.as_ptr()).cell_size as usize,
                    (*block.as_ptr()).cell_count,
                );
                for i in 0..count as usize {
                    let cell = NonNull::new_unchecked(cell_at(block, i, size));
                    if cell.as_ref().kind != Kind::Free {
                        f(cell, size);
                    }
                }
            }
        }
        for (&addr, large) in &self.large {
            f(
                NonNull::new(addr as *mut Cell).expect("allocated"),
                large.used,
            );
        }
    }

    /// Whether the running or last mark phase reached `cell`.
    ///
    /// # Safety
    /// `cell` points at a cell of this heap.
    pub unsafe fn is_marked(&self, cell: NonNull<Cell>) -> bool {
        let addr = cell.as_ptr() as usize;
        // SAFETY: by the contract; the `gc` byte says where the cell is.
        unsafe {
            let gc = cell.as_ref().gc;
            if gc != 0 {
                return gc & GC_STATIC != 0 || self.large.get(&addr).is_some_and(|l| l.marked);
            }
            let base = addr & !(BLOCK_SIZE - 1);
            let block = &*(base as *const Block);
            let index = index_of(block, addr - base);
            block.marks[index / 64] >> (index % 64) & 1 != 0
        }
    }
}

/// Whether a cell refers to nothing: flat strings, and there are many of them.
///
/// # Safety
/// `cell` is live.
#[inline(always)]
unsafe fn is_leaf(cell: NonNull<Cell>) -> bool {
    use crate::string::str_flag::{ROPE, SLICE};
    // SAFETY: by the contract.
    let header = unsafe { cell.as_ref() };
    match header.kind {
        Kind::String => header.flags & (ROPE | SLICE) == 0,
        kind => kind == Kind::BigInt,
    }
}

const FREE: Cell = Cell {
    shape: 0,
    kind: Kind::Free,
    gc: 0,
    flags: 0,
};

/// `Cell::gc`: the cell was allocated on its own, not in a block.
pub const GC_LARGE: u8 = 1;
/// `Cell::gc`: the cell is static, so always alive, and refers to nothing.
pub(crate) const GC_STATIC: u8 = 2;

/// # Safety
/// `index` is below the block's cell count and `size` is its cell size.
#[inline(always)]
unsafe fn cell_at(block: NonNull<Block>, index: usize, size: usize) -> *mut Cell {
    // SAFETY: by the contract, inside the block.
    unsafe { (block.as_ptr() as *mut u8).add(BLOCK_HEADER + index * size) as *mut Cell }
}

impl Marker {
    /// To be called when everything is marked and before anything is freed.
    pub(crate) fn time(&self) -> Option<Marking> {
        let (began, now) = (self.began?, time()?);
        // SAFETY: the heap outlives its marker.
        let bytes = unsafe { (*self.heap).bytes };
        Some(Marking {
            began,
            ended: now,
            took: now.saturating_sub(began).saturating_sub(self.other),
            bytes,
        })
    }

    /// Leaves the time since `start` out: for work that there is as much of as
    /// was allocated, which is no reason to collect less often.
    pub(crate) fn not_marking_since(&mut self, start: Option<u64>) {
        if let (Some(start), Some(end)) = (start, time()) {
            self.other += end.saturating_sub(start);
        }
    }

    /// Marks a cell and what it refers to, both later: in `drain`.
    #[inline(always)]
    pub fn mark(&mut self, cell: NonNull<Cell>) {
        self.stack.push(cell);
    }

    /// As `mark`, for what many cells refer to, so that it is marked mostly.
    #[inline]
    pub fn mark_common(&mut self, cell: NonNull<Cell>) {
        // SAFETY: a live cell.
        if self.reach(cell) && !unsafe { is_leaf(cell) } {
            self.fresh.push(cell);
        }
    }

    /// Marks a cell and says whether that is news. The caller sees to what the
    /// cell refers to.
    #[inline]
    pub fn reach(&mut self, cell: NonNull<Cell>) -> bool {
        // SAFETY: the caller has a live cell; its `gc` byte says where it is.
        unsafe {
            debug_assert!(cell.as_ref().kind != Kind::Free, "marking a freed cell");
            let addr = cell.as_ptr() as usize;
            let gc = cell.as_ref().gc;
            if gc != 0 {
                // Long ropes are full of the shared strings.
                if gc & GC_STATIC != 0 {
                    return false;
                }
                let heap = &mut *(self.heap as *mut Heap);
                match heap.large.get_mut(&addr) {
                    Some(large) if !large.marked => large.marked = true,
                    _ => return false,
                }
            } else {
                let base = addr & !(BLOCK_SIZE - 1);
                let block = &mut *(base as *mut Block);
                let index = index_of(block, addr - base);
                let word = &mut block.marks[index / 64];
                let bit = 1u64 << (index % 64);
                if *word & bit != 0 {
                    return false;
                }
                *word |= bit;
            }
            true
        }
    }

    /// Tells how much of a cell with much room is in use.
    #[cold]
    pub(crate) fn trim_tail(&mut self, cell: NonNull<Cell>, size: usize) {
        // SAFETY: the heap outlives its marker, which has it to itself.
        unsafe { (*(self.heap as *mut Heap)).trim_tail(cell, size) };
    }

    #[inline(always)]
    pub fn value(&mut self, value: Value) {
        if let Some(cell) = value.as_cell() {
            self.mark(cell);
        }
    }

    /// The values must stay where they are until the marker is done.
    pub fn values(&mut self, values: &[Value]) {
        if values.len() > LIST_PART {
            self.lists.push(List {
                at: NonNull::from(&values[0]),
                rows: values.len(),
                width: 1,
                used: 1,
            });
            return;
        }
        for &value in values {
            self.value(value);
        }
    }

    /// Marks the values that rows start with. As with `values`, a long table goes
    /// onto the stack in parts: all of it at once would make that as large as
    /// the table.
    ///
    /// # Safety
    /// A `T` starts with `used` values. The rows must stay where they are until
    /// the marker is done.
    pub(crate) unsafe fn rows<T>(&mut self, rows: &[T], used: usize) {
        const { assert!(size_of::<T>().is_multiple_of(size_of::<Value>()) && size_of::<T>() != 0) };
        debug_assert!(used * size_of::<Value>() <= size_of::<T>());
        if let Some(first) = rows.first() {
            self.lists.push(List {
                at: NonNull::from(first).cast(),
                rows: rows.len(),
                width: size_of::<T>() / size_of::<Value>(),
                used,
            });
        }
    }

    /// Marks the cell a word points into, if it points into one.
    #[inline]
    pub fn guess(&mut self, word: usize) {
        // SAFETY: the heap outlives its marker.
        if let Some(cell) = unsafe { (*self.heap).find_cell(word) } {
            self.mark(cell);
            // Whoever has a string may have its text as well.
            if let Some(base) = crate::string::base_of(cell) {
                self.mark(base);
            }
        }
    }

    /// Scans a native stack range.
    ///
    /// # Safety
    /// `low..high` is readable.
    #[inline(never)]
    pub unsafe fn scan_stack(&mut self, low: usize, high: usize) {
        let mut at = low.next_multiple_of(8);
        while at + 8 <= high {
            // SAFETY: by the contract. Volatile, because the compiler knows
            // nothing about these slots.
            let word = unsafe { (at as *const usize).read_volatile() };
            self.guess(word);
            at += 8;
        }
    }

    pub fn is_marked(&self, cell: NonNull<Cell>) -> bool {
        // SAFETY: the heap outlives its marker and the cell is one of its own.
        unsafe { (*self.heap).is_marked(cell) }
    }

    /// Marks until nothing new is found, and calls `trace` with every cell that
    /// it marks and that refers to others.
    ///
    /// Most cells are not in the processor's cache, and waiting for them is what
    /// marking spends its time on. So the next few are asked for in advance.
    pub fn drain(&mut self, trace: impl Fn(NonNull<Cell>, &mut Marker)) {
        const AHEAD: usize = 8;
        let mut coming: [Option<NonNull<Cell>>; AHEAD] = [None; AHEAD];
        let (mut at, mut idle) = (0, 0);
        while idle < AHEAD {
            while let Some(cell) = self.fresh.pop() {
                trace(cell, self);
            }
            // A part can be all numbers.
            while self.stack.is_empty() && self.next_part() {}
            let next = self.stack.pop();
            idle += 1;
            if let Some(next) = next {
                prefetch(next.as_ptr());
                idle = 0;
            }
            let cell = std::mem::replace(&mut coming[at % AHEAD], next);
            at += 1;
            let Some(cell) = cell else { continue };
            idle = 0;
            // SAFETY: a live cell.
            if self.reach(cell) && !unsafe { is_leaf(cell) } {
                trace(cell, self);
            }
        }
        debug_assert!(self.stack.is_empty() && self.lists.is_empty() && self.fresh.is_empty());
    }

    /// Puts the next part of a long list onto the stack, if there is one.
    fn next_part(&mut self) -> bool {
        let Some(List {
            at,
            rows,
            width,
            used,
        }) = self.lists.pop()
        else {
            return false;
        };
        let part = rows.min(LIST_PART / used);
        if part < rows {
            // SAFETY: inside the list.
            let rest = unsafe { at.add(part * width) };
            self.lists.push(List {
                at: rest,
                rows: rows - part,
                width,
                used,
            });
        }
        if width > 1 {
            for row in 0..part {
                // SAFETY: by the contract of `rows`.
                let row = unsafe { std::slice::from_raw_parts(at.add(row * width).as_ptr(), used) };
                row.iter().for_each(|&value| self.value(value));
            }
            return true;
        }
        // SAFETY: by the contract of `values`.
        let values = unsafe { std::slice::from_raw_parts(at.as_ptr(), part) };
        if !values[0].is_cell() && !has_cells(values) {
            self.numbers += size_of_val(values);
            return true;
        }
        for &value in values {
            self.value(value);
        }
        true
    }
}

/// Whether there is something to mark among the values. Without a branch for
/// each this takes a few instructions for several at once.
fn has_cells(values: &[Value]) -> bool {
    values.iter().fold(false, |any, v| any | v.is_cell())
}

/// How many values of a list go onto the mark stack at a time.
const LIST_PART: usize = 128;

/// Asks for memory that is needed soon.
#[inline(always)]
fn prefetch(at: *const Cell) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    // SAFETY: a hint, which does nothing else.
    unsafe {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        _mm_prefetch::<_MM_HINT_T0>(at as *const i8);
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    // SAFETY: as above.
    unsafe {
        std::arch::asm!("prfm pldl1keep, [{0}]", in(reg) at, options(nostack, preserves_flags, readonly));
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let _ = at;
}

impl Drop for Heap {
    fn drop(&mut self) {
        // SAFETY: nothing runs after this, so every cell is dead.
        unsafe {
            for blocks in &self.blocks {
                for &block in blocks {
                    if !block.as_ref().owns_data {
                        continue;
                    }
                    let (size, count) = (
                        (*block.as_ptr()).cell_size as usize,
                        (*block.as_ptr()).cell_count,
                    );
                    for i in 0..count as usize {
                        let cell = NonNull::new_unchecked(cell_at(block, i, size));
                        if (self.needs_drop)(cell.as_ref().kind) {
                            (self.drop_cell)(cell);
                        }
                    }
                }
            }
            for (&addr, large) in &self.large {
                let cell = NonNull::new_unchecked(addr as *mut Cell);
                if (self.needs_drop)(cell.as_ref().kind) {
                    (self.drop_cell)(cell);
                }
                dealloc(addr as *mut u8, large.layout);
            }
            self.chunks.iter().for_each(|c| dealloc(c.as_ptr(), CHUNK));
        }
    }
}

/// Processor time of this thread in nanoseconds, or what comes near. `None`
/// where there is no clock.
pub(crate) fn time() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: writes to `t` only.
        let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        (result == 0).then_some(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
    }
    #[cfg(windows)]
    {
        // Windows counts the time of threads in steps that are too long.
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = START.get_or_init(std::time::Instant::now);
        Some(start.elapsed().as_nanos() as u64)
    }
    #[cfg(not(any(unix, windows)))]
    None
}

/// Makes sure a word is still on the stack or in a register here.
///
/// The compiler forgets a pointer after its last use, so code that goes on
/// with something *derived* from a cell (an id, a length, a raw address inside
/// another cell) while it allocates must end with this.
#[inline(always)]
pub fn keep_alive<T: Copy>(value: T) {
    const { assert!(size_of::<T>() == 8) };
    // SAFETY: the size was checked; the assembly is empty.
    #[cfg(all(not(miri), any(target_arch = "x86_64", target_arch = "aarch64")))]
    unsafe {
        let word: u64 = std::mem::transmute_copy(&value);
        std::arch::asm!("/* {0} */", in(reg) word, options(nomem, nostack, preserves_flags));
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    std::hint::black_box(&value);
}

/// Calls `f` with the current stack pointer after spilling the callee-saved
/// registers, where a value may live that is nowhere in memory.
#[inline(never)]
pub fn with_spilled_registers(f: &mut dyn FnMut(usize)) {
    // In pairs, as whole vector registers go here.
    let mut saved = [[0usize; 2]; 14];
    // SAFETY: stores registers into `saved` and changes nothing else.
    #[cfg(all(not(miri), target_arch = "x86_64"))]
    unsafe {
        std::arch::asm!(
            "mov [{0}], rbx", "mov [{0} + 8], rbp", "mov [{0} + 16], r12",
            "mov [{0} + 24], r13", "mov [{0} + 32], r14", "mov [{0} + 40], r15",
            "mov [{0} + 48], rdi", "mov [{0} + 56], rsi",
            in(reg) saved.as_mut_ptr(), options(nostack, preserves_flags)
        );
    }
    // A copy of two values at once goes through a vector register, and Windows
    // keeps some of them across calls.
    // SAFETY: as above, into the part after the first four pairs.
    #[cfg(all(not(miri), windows, target_arch = "x86_64"))]
    unsafe {
        std::arch::asm!(
            "movups [{0}], xmm6", "movups [{0} + 16], xmm7", "movups [{0} + 32], xmm8",
            "movups [{0} + 48], xmm9", "movups [{0} + 64], xmm10", "movups [{0} + 80], xmm11",
            "movups [{0} + 96], xmm12", "movups [{0} + 112], xmm13",
            "movups [{0} + 128], xmm14", "movups [{0} + 144], xmm15",
            in(reg) saved[4..].as_mut_ptr(), options(nostack, preserves_flags)
        );
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{0}]", "stp x21, x22, [{0}, #16]", "stp x23, x24, [{0}, #32]",
            "stp x25, x26, [{0}, #48]", "stp x27, x28, [{0}, #64]", "str x29, [{0}, #80]",
            "stp d8, d9, [{0}, #96]", "stp d10, d11, [{0}, #112]",
            "stp d12, d13, [{0}, #128]", "stp d14, d15, [{0}, #144]",
            in(reg) saved.as_mut_ptr(), options(nostack, preserves_flags)
        );
    }
    let low = std::hint::black_box(&mut saved) as *mut _ as usize;
    f(low);
    std::hint::black_box(&saved);
}
