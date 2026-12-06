//! Unified 6 GB VRAM parameter audit and regression gate.
//!
//! Run with:
//! `cargo test -p larp-gpu --lib vram_audit_tests -- --nocapture`
//!
//! Every future optimization pass should keep these invariants green for both
//! 6 GB GPUs (RTX 4050 ~5,152 MiB DXGI local budget) and 12 GB+ GPUs.

use crate::cardmem::{self, Figures};
use crate::{heaps, shadow, sparse, texheap};

const MIB: u64 = 1 << 20;
/// Observed DXGI local VRAM budget on a 6 GB RTX 4050 Laptop GPU under Windows.
const RTX_4050_BUDGET: u64 = 5152 * MIB;
/// Typical DXGI local VRAM budget on a 12 GB desktop GPU.
const HIGH_VRAM_BUDGET: u64 = 11264 * MIB;

#[test]
fn six_gb_vram_parameter_matrix_and_envelope() {
    let f_idle = Figures { budget: RTX_4050_BUDGET, system: RTX_4050_BUDGET, used: 2048 * MIB };
    let f_pressure = Figures { budget: RTX_4050_BUDGET, system: RTX_4050_BUDGET, used: f_idle.target() };

    let low = cardmem::low(RTX_4050_BUDGET);
    let target_mb = f_idle.target() / MIB;
    let reserve_mb = f_idle.reserve() / MIB;
    let place_limit_mb = f_idle.placement_limit() / MIB;
    let stream_mb = cardmem::stream_budget(RTX_4050_BUDGET).expect("6 GB GPU must compute auto stream budget") / MIB;
    let [tex_main, tex_small] = texheap::block_sizes(Some(RTX_4050_BUDGET));
    let (shadow_least, shadow_most) = shadow::card_limits(heaps::low_card_budget(Some(f_idle)), None);
    let sparse_idle_ms = sparse::idle_delay(Some(f_idle)) / 1_000;
    let sparse_pressure_ms = sparse::idle_delay(Some(f_pressure)) / 1_000;
    let card_heap_mb = if heaps::low_card_budget(Some(f_idle)) { heaps::LOW_CARD_HEAP / MIB } else { heaps::HEAP / MIB };

    println!("=== LARP 6 GB VRAM PARAMETER AUDIT (budget = {} MiB) ===", RTX_4050_BUDGET / MIB);
    println!("  low_vram_mode       : {low}");
    println!("  target_vram         : {target_mb} MiB (reserve {reserve_mb} MiB)");
    println!("  placeable_limit     : {place_limit_mb} MiB");
    println!("  auto_stream_budget  : {stream_mb} MiB");
    println!("  texheap_blocks      : {} MiB main / {} MiB 4K-small", tex_main / MIB, tex_small / MIB);
    println!("  card_buffer_heap    : {card_heap_mb} MiB");
    println!("  shadow_card_limits  : least {} MiB / cap {} MiB", shadow_least / MIB, shadow_most / MIB);
    println!("  sparse_idle_unmap   : {sparse_idle_ms} ms (normal) / {sparse_pressure_ms} ms (pressure)");

    // Core 6 GB safety gates
    assert!(low, "RTX 4050 budget must trigger low-VRAM mode");
    assert!(target_mb < 5152 && target_mb >= 4600, "target VRAM {target_mb} MiB out of expected 6 GB range");
    assert!(reserve_mb <= 160, "reserve {reserve_mb} MiB is too large for a 6 GB card");
    assert!(place_limit_mb <= 2100, "placeable limit {place_limit_mb} MiB is too permissive for 6 GB");
    assert!((1400..=2600).contains(&stream_mb), "auto stream budget {stream_mb} MiB outside safe 6 GB range");
    assert!(tex_main <= 16 * MIB && tex_small <= 8 * MIB, "texture heap blocks too coarse for 6 GB");
    assert!(card_heap_mb <= 32, "Kind::Card buffer heap {card_heap_mb} MiB too coarse for 6 GB");
    assert!(shadow_most <= 512 * MIB, "shadow card cap {} MiB too large for 6 GB", shadow_most / MIB);
    assert!(sparse_idle_ms <= 1000 && sparse_pressure_ms <= 500, "sparse unmap delays too slow for 6 GB");

    // Combined envelope check: stream + shadow cap + estimated fixed pools (alias ~450 + RT ~300 + fed ~250 + driver ~500 = 1500 MiB)
    let estimated_fixed_mb = 1500u64;
    let projected_total_mb = stream_mb + (shadow_most / MIB) + estimated_fixed_mb;
    println!("  projected_envelope  : {projected_total_mb} MiB (stream {stream_mb} + shadow {} + fixed ~{estimated_fixed_mb})", shadow_most / MIB);
    assert!(
        projected_total_mb <= RTX_4050_BUDGET / MIB,
        "projected 6 GB envelope ({projected_total_mb} MiB) exceeds RTX 4050 DXGI budget ({} MiB)",
        RTX_4050_BUDGET / MIB
    );
}

#[test]
fn high_vram_cards_keep_unthrottled_defaults() {
    let f_high = Figures { budget: HIGH_VRAM_BUDGET, system: HIGH_VRAM_BUDGET, used: 4096 * MIB };
    assert!(!cardmem::low(HIGH_VRAM_BUDGET), "12 GB GPU must not enter low-VRAM mode");
    assert_eq!(cardmem::stream_budget(HIGH_VRAM_BUDGET), None, "12 GB GPU must keep title's own stream budget");
    assert_eq!(texheap::block_sizes(Some(HIGH_VRAM_BUDGET)), [64 * MIB, 64 * MIB]);
    assert!(!heaps::low_card_budget(Some(f_high)));
    assert_eq!(shadow::card_limits(false, None), (1 * MIB, 1024 * MIB));
    assert_eq!(sparse::idle_delay(Some(f_high)), 2_000_000);
}
