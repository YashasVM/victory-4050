//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps sized for the
//! card's budget in three pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. When a texture finds no room, the allocator asks the cache
//! to trim before making a heap. A texture larger than a pool's block has
//! a heap of its own. These allocations are counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        main_block: u64,
        small_block: u64,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        room: u64,
        trim: extern "C" fn(u64, u32) -> u64,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_texture_heap(texture: *mut c_void, heap: *mut usize, pool: *mut u32, count: *mut usize) -> bool;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, main: *mut u64, small: *mut u64, pooled: *mut u64);
}

/// Choose fixed block sizes once, when the pools are created. Smaller
/// blocks let a pool give back memory in smaller increments as it empties.
pub(crate) fn block_sizes(budget: Option<u64>) -> [u64; 2] {
    match budget {
        Some(bytes) if crate::cardmem::low(bytes) => [16 << 20, 8 << 20],
        Some(bytes) if bytes < 10 << 30 => [32 << 20, 16 << 20],
        _ => [64 << 20, 64 << 20],
    }
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator {
    raw: *mut c_void,
    main_block: u64,
    small_block: u64,
}
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR
        .get_or_init(|| {
            let [main_block, small_block] = block_sizes(crate::cardmem::policy_budget());
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), main_block, small_block, &mut allocator).ok()?;
                    Ok(Allocator { raw: allocator, main_block, small_block })
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: D3D12 Memory Allocator heaps of {} MiB in the main pools and {} MiB in the 4 KiB pool",
                        main_block >> 20,
                        small_block >> 20,
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

fn growth_room() -> u64 {
    crate::cardmem::texture_memory().0.map_or(u64::MAX, |f| f.growth_room())
}

// Called synchronously after an allocation attempt, outside D3D12MA locks.
extern "C" fn trim(growth: u64, pool: u32) -> u64 {
    crate::mips::trim_for_allocation(growth, pool);
    growth_room()
}

pub(crate) struct TextureHeap {
    pub(crate) address: usize,
    pub(crate) pool: u32,
    pub(crate) allocations: usize,
}

/// The heap of a live placed texture and how many allocations share it.
pub(crate) fn texture_heap(texture: &ID3D12Resource) -> Option<TextureHeap> {
    let mut heap = TextureHeap { address: 0, pool: 0, allocations: 0 };
    // SAFETY: the resource is live and the out pointers are ours.
    unsafe { larp_d3d12ma_texture_heap(texture.as_raw(), &mut heap.address, &mut heap.pool, &mut heap.allocations) }
        .then_some(heap)
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let room = growth_room();
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.raw,
            host.device.as_raw(),
            desc,
            state.0,
            room,
            trim,
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    if how & 1 != 0 {
        crate::cardmem::add(crate::cardmem::PAST_TARGET, 1);
    }
    if how & 2 != 0 {
        crate::cardmem::add(crate::cardmem::OWN_HEAP, 1);
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.raw, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

pub(crate) struct Blocks {
    pub(crate) main_count: u64,
    pub(crate) main_size: u64,
    pub(crate) small_count: u64,
    pub(crate) small_size: u64,
    pub(crate) own_bytes: u64,
}

/// The main and small pools' heap counts and sizes, and the bytes in
/// single-texture heaps. A pass over the heaps for the periodic log.
pub(crate) fn blocks() -> Option<Blocks> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut main_count, mut small_count, mut pooled, mut all, mut taken) = (0, 0, 0, 0, 0);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.raw, &mut main_count, &mut small_count, &mut pooled);
        larp_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some(Blocks {
        main_count,
        main_size: allocator.main_block,
        small_count,
        small_size: allocator.small_block,
        own_bytes: all.saturating_sub(pooled),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_sized_for_the_effective_budget() {
        let low = 13 << 29;
        let large = 10 << 30;
        let mib = 1 << 20;
        assert_eq!(block_sizes(Some(5400 * mib)), [16 * mib, 8 * mib]);
        assert_eq!(block_sizes(Some(low)), [16 * mib, 8 * mib]);
        assert_eq!(block_sizes(Some(low + 1)), [32 * mib, 16 * mib]);
        assert_eq!(block_sizes(Some(large - 1)), [32 * mib, 16 * mib]);
        assert_eq!(block_sizes(Some(large)), [64 * mib, 64 * mib]);
        assert_eq!(block_sizes(None), [64 * mib, 64 * mib]);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with enhanced barriers"]
    fn pressure_tries_the_cache_before_creating_a_heap() {
        use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        static TRIMMED: AtomicU64 = AtomicU64::new(0);
        static POOL: AtomicU32 = AtomicU32::new(u32::MAX);
        extern "C" fn trim(growth: u64, pool: u32) -> u64 {
            TRIMMED.fetch_add(growth, Relaxed);
            POOL.store(pool, Relaxed);
            0
        }

        let host = crate::host::host().expect("D3D12 host");
        let a = allocator(host).expect("texture allocator");
        eprintln!(
            "Testing {} with {} MiB main and {} MiB small texture blocks",
            crate::host::wait_test_support::adapter_name(host),
            a.main_block >> 20,
            a.small_block >> 20,
        );
        // Use the RT/DS pool, which the other host tests do not allocate from.
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let allocate = || {
            let mut raw = std::ptr::null_mut();
            let (mut bytes, mut how, mut saved) = (0, 0, 0);
            // SAFETY: the allocator and device are live and the pointers refer to our inputs and outputs.
            unsafe {
                larp_d3d12ma_texture(
                    a.raw,
                    host.device.as_raw(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    0,
                    trim,
                    &mut raw,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
                .ok()
                .expect("place a texture at the target");
                assert!(!raw.is_null());
                (ID3D12Resource::from_raw(raw), how)
            }
        };
        let (first, how) = allocate();
        assert_eq!(how, 1);
        assert_eq!(TRIMMED.load(Relaxed), a.main_block);
        assert_eq!(POOL.load(Relaxed), 1);
        let (second, how) = allocate();
        assert_eq!(how, 0);
        assert_eq!(TRIMMED.load(Relaxed), a.main_block);
        let first = texture_heap(&first).expect("first texture's heap");
        let second = texture_heap(&second).expect("second texture's heap");
        assert_eq!(first.address, second.address);
        assert_eq!(first.pool, 1);
        assert_eq!(first.allocations, 2);
    }
}
