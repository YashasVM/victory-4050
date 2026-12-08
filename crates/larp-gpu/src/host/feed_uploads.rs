//! Graphics-queue uploads for fed, object and taken buffers.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use super::{
    CopyClass, CopyRef, Host, compile, copy_runs, copy_stream, root_param_descriptor,
    root_signature_from_params, transition,
};

pub(super) fn mode() -> Option<bool> {
    static MODE: OnceLock<Option<bool>> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var_os("LARP_FEED_ON_GRAPHICS");
        let mode = match value.as_deref() {
            Some(v) if !super::on_wine() && v == "1" => Some(true),
            Some(v) if !super::on_wine() && v == "copy" => Some(false),
            _ => None,
        };
        if let Some(scatter) = mode {
            tracing::info!(scatter, "buffer uploads on the graphics queue");
        }
        mode
    })
}

// One group per span. A group owns only the dwords of its span, and the
// existing copy planner ensures that groups in a run cannot overlap.
const SOURCE: &str = r#"
ByteAddressBuffer packets : register(t0);
ByteAddressBuffer upload : register(t1);
RWByteAddressBuffer heap : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint3 span = packets.Load3(group.x * 16);
    for (uint i = lane; i < span.z; i += 64) {
        heap.Store(span.y + 4 * i, upload.Load(span.x + 4 * i));
    }
}
"#;

struct Pipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pipeline(device: &ID3D12Device) -> Option<&'static Pipeline> {
    static PIPELINE: OnceLock<Option<Pipeline>> = OnceLock::new();
    PIPELINE
        .get_or_init(|| match make_pipeline(device) {
            Ok(pipeline) => Some(pipeline),
            Err(error) => {
                tracing::warn!(%error, "fed heap scatter unavailable, using graphics queue copies");
                None
            }
        })
        .as_ref()
}

fn make_pipeline(device: &ID3D12Device) -> windows::core::Result<Pipeline> {
    let bytecode = compile(SOURCE, s!("main"), s!("cs_5_1"))?;
    let root = root_signature_from_params(
        device,
        &[
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ],
    )?;
    // SAFETY: the root and bytecode outlive pipeline creation.
    let pso = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytecode.as_ptr().cast(),
                BytecodeLength: bytecode.len(),
            },
            ..Default::default()
        })?
    };
    Ok(Pipeline { root, pso })
}

type Packet = [u32; 4];
const PACKET_BYTES: usize = size_of::<Packet>();
const MAX_DISPATCH: usize = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION as usize;

fn packet(src: u64, dst: u64, len: u64) -> Option<Packet> {
    // Keep full fills and large ranges on the copy hardware. Unaligned
    // spans must use byte-exact copies rather than rewriting edge dwords.
    if len == 0 || len > 64 * 1024 || (src | dst | len) & 3 != 0 {
        return None;
    }
    u32::try_from(src.checked_add(len - 1)?).ok()?;
    u32::try_from(dst.checked_add(len - 1)?).ok()?;
    Some([src as u32, dst as u32, (len / 4) as u32, 0])
}

struct Span {
    copy: usize,
    len: u64,
    packet: Option<Packet>,
}

fn same_source(copies: &[CopyRef<'_>], a: &Span, b: &Span) -> bool {
    match (a.packet.is_some(), b.packet.is_some()) {
        (false, false) => true,
        (true, true) => {
            let (a, b) = (&copies[a.copy], &copies[b.copy]);
            a.to == b.to && a.from == b.from
        }
        _ => false,
    }
}

/// Returns copy, dispatch and byte counts plus the packet buffer to keep
/// alive through consumer submission completion.
///
/// SAFETY: list is open on a direct allocator and all copy ranges are valid.
pub(super) unsafe fn record(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    copies: &[CopyRef<'_>],
    scatter: bool,
) -> ([u64; 3], Option<(ID3D12Resource, usize)>) {
    let fed = copies
        .iter()
        .find(|c| matches!(c.class, CopyClass::Heap))
        .map(|c| c.to);
    let pipeline = fed.filter(|_| scatter).and_then(|_| pipeline(&host.device));
    let info = |i: usize| {
        let c = &copies[i];
        (
            c.to.as_raw() as usize,
            c.from.as_raw() as usize,
            c.at,
            c.offset,
            c.len,
            c.class as usize,
        )
    };
    let mut runs = copy_stream::prepare(copies.len(), info, || copy_runs(copies));
    let Some(pipeline) = pipeline else {
        let mut counts = [0u64; 3];
        for run in 0..runs.len() {
            runs.emit(run, info, true, |i, len| {
                let c = &copies[i];
                // SAFETY: valid ranges in a dedicated direct list. The
                // buffers promote from COMMON and legacy copies are ordered.
                unsafe { list.CopyBufferRegion(c.to, c.at, c.from, c.offset, len) };
                counts[0] += 1;
                counts[2] += len;
            });
        }
        return (counts, None);
    };
    let mut spans = Vec::with_capacity(copies.len());
    let mut scatter_spans = Vec::new();
    let mut ends = Vec::with_capacity(runs.len());
    let mut needs_table = false;
    for run in 0..runs.len() {
        runs.emit(run, info, true, |i, len| {
            let c = &copies[i];
            let packet = if matches!(c.class, CopyClass::Heap) {
                packet(c.offset, c.at, len)
            } else {
                None
            };
            let span = Span {
                copy: i,
                len,
                packet,
            };
            if packet.is_some() {
                scatter_spans.push(span);
            } else {
                spans.push(span);
            }
        });
        // A run's destinations do not overlap. Keep byte copies together
        // before scatter to avoid alternating COPY and UAV cache flushes.
        needs_table |= scatter_spans
            .windows(2)
            .any(|s| same_source(copies, &s[0], &s[1]));
        spans.append(&mut scatter_spans);
        ends.push(spans.len());
    }
    let table = if needs_table {
        let size = spans.len() * PACKET_BYTES;
        host.upload_buffer(crate::hostmem::Pool::Upload, size as u64)
            .map(|(buffer, data)| {
                for (i, span) in spans.iter().enumerate() {
                    if let Some(packet) = span.packet {
                        // SAFETY: this slot is within the fresh upload mapping.
                        unsafe {
                            data.add(i * PACKET_BYTES)
                                .cast::<Packet>()
                                .write_unaligned(packet)
                        };
                    }
                }
                (buffer, size)
            })
    } else {
        None
    };
    // SAFETY: live upload resource, with a GPU address spanning the table.
    let table_address = table
        .as_ref()
        .map(|(b, _)| unsafe { b.GetGPUVirtualAddress() });
    if table_address.is_some() {
        // SAFETY: this open direct list owns the root and pipeline bindings.
        unsafe {
            list.SetComputeRootSignature(&pipeline.root);
            list.SetPipelineState(&pipeline.pso);
        }
    }

    let mut counts = [0u64; 3];
    let mut start = 0;
    // The upload list gets its own ExecuteCommandLists scope. Buffers
    // enter in COMMON and native copies follow legacy copy ordering.
    let mut fed_state = D3D12_RESOURCE_STATE_COMMON;
    for end in ends {
        let mut slot = start;
        for group in spans[start..end].chunk_by(|a, b| same_source(copies, a, b)) {
            let dispatch = table_address
                .filter(|_| (2..=MAX_DISPATCH).contains(&group.len()) && group[0].packet.is_some());
            if let Some(table_address) = dispatch {
                let c = &copies[group[0].copy];
                // SAFETY: all spans in this group share the two live
                // buffers and only read their own initialized packet.
                unsafe {
                    if fed_state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                    // Borrow the live resource without incrementing its refcount.
                                    pResource: std::mem::transmute_copy(c.to),
                                }),
                            },
                        }]);
                    } else {
                        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                        list.ResourceBarrier(&[transition(c.to, fed_state, uav)]);
                        fed_state = uav;
                    }
                    list.SetComputeRootShaderResourceView(1, c.from.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(2, c.to.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(
                        0,
                        table_address + (slot * PACKET_BYTES) as u64,
                    );
                    list.Dispatch(group.len() as u32, 1, 1);
                }
                counts[1] += 1;
            } else {
                for s in group {
                    let c = &copies[s.copy];
                    // SAFETY: valid source and destination ranges as planned.
                    unsafe {
                        if matches!(c.class, CopyClass::Heap)
                            && fed_state != D3D12_RESOURCE_STATE_COPY_DEST
                        {
                            let dest = D3D12_RESOURCE_STATE_COPY_DEST;
                            list.ResourceBarrier(&[transition(c.to, fed_state, dest)]);
                            fed_state = dest;
                        }
                        list.CopyBufferRegion(c.to, c.at, c.from, c.offset, s.len);
                    }
                    counts[0] += 1;
                }
            }
            counts[2] += group.iter().map(|s| s.len).sum::<u64>();
            slot += group.len();
        }
        start = end;
    }
    (counts, table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scatter_packets_cover_exact_dword_spans() {
        assert_eq!(packet(16, 28, 12), Some([16, 28, 3, 0]));
        assert_eq!(packet(16, 28, 0), None);
        assert_eq!(packet(16, 28, 13), None);
        assert_eq!(packet(17, 28, 12), None);
        assert_eq!(packet(16, 29, 12), None);
        assert_eq!(packet(0, 0, 64 * 1024 + 4), None);
        assert!(packet(0, u64::from(u32::MAX) - 3, 4).is_some());
        assert_eq!(packet(0, u64::from(u32::MAX) - 3, 8), None);
        assert_eq!(packet(u64::MAX - 3, 0, 8), None);
    }

    #[test]
    fn overlapping_snapshots_keep_the_latest_bytes_with_inline_edges() {
        let writes = [
            (0, 0, b"abcdefgh".as_slice()),
            (8, 4, b"IJKLMNOP".as_slice()),
            (16, 7, b"XYZ".as_slice()),
        ];
        let info = |i: usize| (1, writes[i].1, writes[i].2.len() as u64);
        let runs = super::super::copy_runs_core(writes.len(), info);
        let mut replayed = [0; 12];
        for run in runs {
            // Match the implementation's inline-first scheduling inside a
            // disjoint run and its barrier before another run can write.
            for scatter in [false, true] {
                for &i in &run {
                    let (src, dst, bytes) = writes[i];
                    let dst = dst as usize;
                    if packet(src, dst as u64, bytes.len() as u64).is_some() == scatter {
                        replayed[dst..dst + bytes.len()].copy_from_slice(bytes);
                    }
                }
            }
        }
        assert_eq!(&replayed, b"abcdIJKXYZOP");
    }

    #[test]
    fn scatter_shader_compiles() {
        if !super::super::on_wine() {
            assert!(
                !compile(SOURCE, s!("main"), s!("cs_5_1"))
                    .unwrap()
                    .is_empty()
            );
        }
    }
}
