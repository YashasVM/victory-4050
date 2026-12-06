//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), then several orders tried to find the
//! smallest heap. Each member goes at the lowest aligned offset where
//! everything it overlaps shares a page with it. A host whose heaps hold
//! one kind of resource gets separate heaps for targets, other textures
//! and buffers. A late or changed member can use an unused gap in a heap,
//! or gets memory of its own if none fits (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `larp_hle`'s table of pages is
//! asked without waiting for it. A place is fixed for the layout's life,
//! including a gap assigned on first use. Concurrent copies of the same
//! member and description use the same place.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap, ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// Distinguishes a later object reusing the same address or pointer.
    id: u64,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    member: u64,
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
}

struct PoolHeap {
    heap: ID3D12Heap,
    alignment: u64,
    /// Bytes outside every planned allocation, including its padding.
    gaps: Vec<Range<u64>>,
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    one_heap: bool,
    heaps: Vec<Option<PoolHeap>>,
    places: HashMap<usize, Place>,
    additional: Vec<Place>,
}

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    next_member: u64,
    layouts: Vec<Layout>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const FILLED_GAP: usize = 8;
const FILLED_GAP_BYTES: usize = 9;
const COUNTS: usize = 10;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let mut guard = state();
    let state = guard.get_or_insert_with(State::default);
    let id = state.next_member;
    state.next_member += 1;
    state.members.insert(address, Member { object, id, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and the offset. `None`: it is made with
/// memory of its own.
pub(crate) fn texture(address: usize, object: usize, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, Some(object), desc, casts);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, None, &buffer_desc(size), &[]);
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
    const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    a.Dimension == b.Dimension
        && a.Width == b.Width
        && a.Height == b.Height
        && a.DepthOrArraySize == b.DepthOrArraySize
        && a.MipLevels == b.MipLevels
        && a.Format == b.Format
        && a.SampleDesc == b.SampleDesc
        && a.Flags == b.Flags
        && a.Alignment == b.Alignment
        && a.Layout == b.Layout
}

fn place(address: usize, object: Option<usize>, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(ID3D12Heap, u64)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let s = g.as_mut()?;
    // An unregistered request would miss the layout anyway. In particular,
    // it must not freeze an incomplete layout before title creation ends.
    let Some(member) = s.members.get(&address).filter(|m| object.is_none_or(|o| m.object == o)) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if member.desc.Dimension != desc.Dimension || (!casts.is_empty() && casts != &*member.casts) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    let host = crate::host::host()?;
    let matches = |l: &Layout| l.range == range && l.placement == placement;
    let index = if let Some(index) = s.layouts.iter().position(matches) {
        index
    } else {
        // The layouts of placements before this one go, and of reservations
        // the title freed: their heaps stay with what is still placed in
        // them.
        let live = crate::regions::pool_ranges();
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        match lay_out(host, &s.members, range, placement) {
            Ok(layout) => s.layouts.push(layout),
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(Why::Empty) => {
                COUNT[LATE].fetch_add(1, Relaxed);
                return None;
            }
        }
        s.layouts.len() - 1
    };
    let layout = &mut s.layouts[index];
    let planned = layout.places.get(&address).filter(|p| p.member == member.id);
    let matches = |p: &&Place| p.member == member.id && same(&p.desc, desc);
    if let Some(place) = planned.filter(matches).or_else(|| layout.additional.iter().find(matches)) {
        return Some((layout.heaps[place.heap].as_ref()?.heap.clone(), place.offset));
    }
    let fallback = if planned.is_some() { UNLIKE } else { LATE };
    let found = layout.place_in_gap(host, member, desc);
    if found.is_none() {
        COUNT[fallback].fetch_add(1, Relaxed);
    }
    found
}

enum Why {
    Busy,
    Empty,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

#[derive(Clone, Copy)]
struct Allocation {
    size: u64,
    alignment: u64,
}

fn allocation(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> Option<Allocation> {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return Some(Allocation { size: desc.Width.next_multiple_of(PAGE as u64), alignment: PAGE as u64 });
    }
    // SAFETY: a plain query on a live device.
    let info = unsafe { host.device.GetResourceAllocationInfo(0, &[*desc]) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0)
        .then_some(Allocation { size: info.SizeInBytes, alignment: info.Alignment.max(PAGE as u64) })
}

fn take_gap(gaps: &mut Vec<Range<u64>>, allocation: Allocation) -> Option<u64> {
    let (i, at, _) = gaps
        .iter()
        .enumerate()
        .filter_map(|(i, gap)| {
            let at = gap.start.next_multiple_of(allocation.alignment);
            (at + allocation.size <= gap.end).then_some((i, at, gap.end - gap.start))
        })
        .min_by_key(|&(_, at, size)| (size, at))?;
    let gap = gaps.swap_remove(i);
    if gap.start < at {
        gaps.push(gap.start..at);
    }
    if at + allocation.size < gap.end {
        gaps.push(at + allocation.size..gap.end);
    }
    Some(at)
}

impl Layout {
    fn place_in_gap(
        &mut self,
        host: &crate::host::Host,
        member: &Member,
        desc: &D3D12_RESOURCE_DESC,
    ) -> Option<(ID3D12Heap, u64)> {
        let index = if self.one_heap { 0 } else { kind(desc) };
        let heap = self.heaps[index].as_mut().filter(|h| !h.gaps.is_empty())?;
        let mut needed = allocation(host, desc)?;
        if !member.casts.is_empty() {
            // Only place a castable texture into a gap if its requirements
            // can be queried. Size the gap for both variants.
            let (size, alignment) = castable_info(host, desc, &member.casts)?;
            needed.size = needed.size.max(size);
            needed.alignment = needed.alignment.max(alignment);
        }
        if needed.alignment > heap.alignment {
            return None;
        }
        let offset = take_gap(&mut heap.gaps, needed)?;
        self.additional.push(Place { member: member.id, heap: index, offset, desc: *desc });
        COUNT[FILLED_GAP].fetch_add(1, Relaxed);
        COUNT[FILLED_GAP_BYTES].fetch_add(needed.size, Relaxed);
        Some((heap.heap.clone(), offset))
    }
}

struct Packing {
    size: u64,
    alignment: u64,
    /// Start, end, and index of each allocation, in start order.
    ranges: Vec<(u64, u64, usize)>,
}

impl Packing {
    fn gaps(&self) -> Vec<Range<u64>> {
        let mut gaps = Vec::new();
        let mut end = 0;
        for &(from, to, _) in &self.ranges {
            if end < from {
                gaps.push(end..from);
            }
            end = end.max(to);
        }
        if end < self.size {
            gaps.push(end..self.size);
        }
        gaps
    }
}

/// First fit in an already chosen order. If a conflicting range intersects
/// the candidate, its aligned end is the first place that clears it.
fn pack_order(allocations: &[Allocation], shares: &[Vec<bool>], order: &[usize]) -> Packing {
    let mut alignment = PAGE as u64;
    let mut top = 0;
    let mut ranges: Vec<(u64, u64, usize)> = Vec::with_capacity(order.len());
    for &i in order {
        let allocation = allocations[i];
        let mut at = 0;
        for &(from, to, j) in &ranges {
            if at + allocation.size <= from {
                break;
            }
            if at < to && !shares[i][j] {
                at = to.next_multiple_of(allocation.alignment);
            }
        }
        let end = at + allocation.size;
        let pos = ranges.partition_point(|&(from, _, _)| from < at);
        ranges.insert(pos, (at, end, i));
        top = top.max(end);
        alignment = alignment.max(allocation.alignment);
    }
    Packing { size: top.next_multiple_of(alignment), alignment, ranges }
}

/// Keep largest-first as a candidate, then try putting high-alignment and
/// high-conflict allocations first. Compare the actual rounded heap sizes.
fn pack(allocations: &[Allocation], shares: &[Vec<bool>], mut order: Vec<usize>) -> (Packing, u64) {
    order.sort_unstable_by_key(|&i| (Reverse(allocations[i].size), i));
    let mut best = pack_order(allocations, shares, &order);
    let baseline = best.size;

    order.sort_unstable_by_key(|&i| (Reverse(allocations[i].alignment), Reverse(allocations[i].size), i));
    let aligned = pack_order(allocations, shares, &order);
    if aligned.size < best.size {
        best = aligned;
    }

    let mut conflicts = vec![(0, 0); allocations.len()];
    for &i in &order {
        let conflicts_with = order.iter().filter(|&&j| i != j && !shares[i][j]);
        conflicts[i] = conflicts_with.fold((0, 0), |(bytes, count), &j| (bytes + allocations[j].size, count + 1));
    }
    order.sort_unstable_by_key(|&i| (Reverse(conflicts[i]), Reverse(allocations[i].size), i));
    let constrained = pack_order(allocations, shares, &order);
    if constrained.size < best.size {
        best = constrained;
    }
    (best, baseline)
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(
    host: &crate::host::Host,
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
) -> Result<Layout, Why> {
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let mut included = Vec::new();
    let mut allocations = Vec::new();
    let mut groups = vec![Vec::new(); if one_heap { 1 } else { 3 }];
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut pages = under(address, m.end).peekable();
        if pages.peek().is_none() {
            continue;
        }
        let Some(mut needed) = allocation(host, &m.desc) else {
            continue;
        };
        if let Some((size, alignment)) = castable_info(host, &m.desc, &m.casts) {
            needed.size = needed.size.max(size);
            needed.alignment = needed.alignment.max(alignment);
        }
        let i = included.len();
        for page in pages {
            by_page.entry(page).or_default().push(i);
        }
        included.push((address, m));
        allocations.push(needed);
        groups[if one_heap { 0 } else { kind(&m.desc) }].push(i);
    }
    if included.is_empty() {
        return Err(Why::Empty);
    }
    let mut shares: Vec<Vec<bool>> = vec![vec![false; included.len()]; included.len()];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = i != j;
            }
        }
    }
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps = Vec::with_capacity(groups.len());
    let mut places = HashMap::with_capacity(included.len());
    let mut held = 0u64;
    let mut saved = 0u64;
    for (n, order) in groups.into_iter().enumerate() {
        if order.is_empty() {
            heaps.push(None);
            continue;
        }
        let (packing, baseline) = pack(&allocations, &shares, order);
        for &(offset, _, i) in &packing.ranges {
            let (address, m) = included[i];
            places.insert(address, Place { member: m.id, heap: n, offset, desc: m.desc });
        }
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: packing.size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: packing.alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for this group of host copies: each gets memory of its own"
            );
            COUNT[NO_HEAP].fetch_add(1, Relaxed);
            heaps.push(None);
            continue;
        };
        let priority = if packing.ranges.iter().any(|&(_, _, i)| kind(&included[i].1.desc) == 0) {
            D3D12_RESIDENCY_PRIORITY_MAXIMUM
        } else {
            D3D12_RESIDENCY_PRIORITY_HIGH
        };
        host.residency_priority(&heap, priority);
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        held += desc.SizeInBytes;
        saved += baseline - packing.size;
        heaps.push(Some(PoolHeap { heap, alignment: packing.alignment, gaps: packing.gaps() }));
    }
    let own: u64 = allocations.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(included.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::debug!(
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s), {} KiB saved over largest-first packing, members overlapping only where the title \
         has them share a page",
        range.0,
        range.1 - range.0,
        included.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.iter().flatten().count(),
        saved >> 10,
    );
    Ok(Layout { range, placement, one_heap, heaps, places, additional: Vec::new() })
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused; layouts put off because the \
         pages' table was busy {}, heaps refused {}; {} requests assigned unused heap space ({} KiB)",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
        c[FILLED_GAP],
        c[FILLED_GAP_BYTES] >> 10,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(count: usize, pairs: &[(usize, usize)]) -> Vec<Vec<bool>> {
        let mut shares = vec![vec![false; count]; count];
        for &(a, b) in pairs {
            shares[a][b] = true;
            shares[b][a] = true;
        }
        shares
    }

    #[test]
    fn conflict_order_improves_largest_first() {
        let mb = 1 << 20;
        let allocations = [8, 7, 6, 5].map(|size| Allocation { size: size * mb, alignment: PAGE as u64 });
        let shares = shared(4, &[(0, 2), (0, 3)]);
        let (best, baseline) = pack(&allocations, &shares, (0..4).collect());
        assert_eq!(baseline, 20 * mb);
        assert_eq!(best.size, 18 * mb);
    }

    #[test]
    fn all_four_member_sharing_patterns_preserve_alignment_and_overlap_rules() {
        let page = PAGE as u64;
        let allocations = [
            Allocation { size: 5 * page, alignment: page },
            Allocation { size: 4 * page, alignment: 4 * page },
            Allocation { size: 3 * page, alignment: page },
            Allocation { size: 2 * page, alignment: 2 * page },
        ];
        let pairs = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];
        for mask in 0..(1 << pairs.len()) {
            let allowed: Vec<_> = pairs.iter().enumerate().filter_map(|(i, &pair)| (mask & (1 << i) != 0).then_some(pair)).collect();
            let shares = shared(4, &allowed);
            let (best, baseline) = pack(&allocations, &shares, (0..4).collect());
            assert!(best.size <= baseline);
            assert!(best.size.is_multiple_of(4 * page));
            assert_eq!(best.ranges.len(), 4);
            for (rank, &(from, to, i)) in best.ranges.iter().enumerate() {
                assert!(from.is_multiple_of(allocations[i].alignment));
                assert_eq!(to - from, allocations[i].size);
                assert!(to <= best.size);
                for &(later, _, j) in &best.ranges[rank + 1..] {
                    assert!(to <= later || shares[i][j], "mask {mask}, members {i} and {j}");
                }
            }
        }
    }

    #[test]
    fn late_placements_can_only_take_aligned_unused_bytes() {
        let page = PAGE as u64;
        let packing = Packing {
            size: 16 * page,
            alignment: 4 * page,
            ranges: vec![(0, 3 * page, 0), (page, 4 * page, 1), (9 * page, 13 * page, 2)],
        };
        let mut gaps = packing.gaps();
        assert_eq!(gaps, vec![4 * page..9 * page, 13 * page..16 * page]);
        assert_eq!(take_gap(&mut gaps, Allocation { size: 2 * page, alignment: 2 * page }), Some(14 * page));
        assert_eq!(take_gap(&mut gaps, Allocation { size: 4 * page, alignment: 4 * page }), Some(4 * page));
        assert_eq!(take_gap(&mut gaps, Allocation { size: 2 * page, alignment: page }), None);
        assert_eq!(take_gap(&mut gaps, Allocation { size: page, alignment: page }), Some(8 * page));
    }
}
