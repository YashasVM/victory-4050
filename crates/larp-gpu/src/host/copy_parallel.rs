//! Parallel COPY-queue command-list recording for large copy batches.
//!
//! Splits a materialized, already-planned sequence of `CopyBufferRegion`
//! operations (with exact `COPY_DEST -> COPY_DEST` enhanced barrier flags at
//! dependent run boundaries) across the submit thread and up to two persistent
//! recorder workers. Each recorder opens and closes its own COPY command list
//! on its own thread-local `COPY` command allocator, and the submit thread
//! executes all closed lists in planned order in a single `ExecuteCommandLists`
//! call.

use std::sync::{Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{COPY_CLASSES, CopyRef, Host, Small, fail};

/// Minimum emitted `CopyBufferRegion` operations to fan out across worker
/// recorders. Below this threshold single-threaded recording avoids wakeups.
pub(super) const PARALLEL_MIN_OPS: usize = 192;
/// Minimum emitted operations to use 3 recorders (submit thread + 2 workers).
const THREE_WAY_MIN_OPS: usize = 384;
const WORKERS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Op {
    pub(super) copy_idx: u32,
    pub(super) len: u64,
    pub(super) barrier_before: bool,
}

pub(super) type ShardOutput = windows::core::Result<(Small, ID3D12CommandList, [u64; 2 * COPY_CLASSES])>;

struct Job {
    host: *const Host,
    copies_ptr: *const CopyRef<'static>,
    copies_len: usize,
    ops_ptr: *const Op,
    ops_len: usize,
}

// SAFETY: `Job` is dispatched synchronously while the submit thread keeps
// `Host`, `copies`, and `ops` alive and immutable until `JoinGuard` waits for
// every worker to finish.
unsafe impl Send for Job {}

struct WorkerState {
    job: Option<Job>,
    result: Option<ShardOutput>,
}

struct Worker {
    lock: Mutex<WorkerState>,
    wake: Condvar,
    done: Condvar,
}

impl Worker {
    fn spawn(index: usize) -> &'static Self {
        let worker: &'static Self = Box::leak(Box::new(Self {
            lock: Mutex::new(WorkerState { job: None, result: None }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }));
        let _ = std::thread::Builder::new()
            .name(format!("larp-copy-rec-{index}"))
            .spawn(move || {
                super::frame_thread();
                super::promote_frame_worker_priority();
                loop {
                    let job = {
                        let mut st = worker.lock.lock().unwrap_or_else(|e| e.into_inner());
                        while st.job.is_none() {
                            st = worker.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        st.job.take().unwrap()
                    };
                    // SAFETY: the submit thread stays blocked in `JoinGuard` until
                    // `st.result` is published below, keeping `host`, `copies`, and
                    // `ops` valid and read-only for the entire call.
                    let out = unsafe {
                        let host = &*job.host;
                        let copies = std::slice::from_raw_parts(job.copies_ptr, job.copies_len);
                        let ops = std::slice::from_raw_parts(job.ops_ptr, job.ops_len);
                        record_shard(host, copies, ops)
                    };
                    let mut st = worker.lock.lock().unwrap_or_else(|e| e.into_inner());
                    st.result = Some(out);
                    worker.done.notify_one();
                }
            });
        worker
    }

    fn dispatch(&self, job: Job) {
        let mut st = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(st.job.is_none() && st.result.is_none());
        st.job = Some(job);
        self.wake.notify_one();
    }

    fn join(&self) -> ShardOutput {
        let mut st = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while st.result.is_none() {
            st = self.done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        st.result.take().unwrap()
    }
}

fn pool() -> &'static [&'static Worker; WORKERS] {
    static POOL: OnceLock<[&'static Worker; WORKERS]> = OnceLock::new();
    POOL.get_or_init(|| [Worker::spawn(0), Worker::spawn(1)])
}

/// Ensures dispatched workers finish before any borrowed slice on the submit
/// thread can be dropped (including during unwind).
struct JoinGuard {
    dispatched: usize,
    workers: &'static [&'static Worker; WORKERS],
}

impl JoinGuard {
    fn take_all(mut self) -> [Option<ShardOutput>; WORKERS] {
        let mut out: [Option<ShardOutput>; WORKERS] = [None, None];
        for i in 0..self.dispatched {
            out[i] = Some(self.workers[i].join());
        }
        self.dispatched = 0;
        out
    }
}

impl Drop for JoinGuard {
    fn drop(&mut self) {
        for i in 0..self.dispatched {
            let _ = self.workers[i].join();
        }
    }
}

/// Computes non-empty contiguous index ranges partitioning `total` ops across
/// `shards` recorders (`1..=3`), preserving exact order.
pub(super) fn partition_ranges(total: usize) -> [(usize, usize); 3] {
    let shards = if total >= THREE_WAY_MIN_OPS {
        3
    } else if total >= PARALLEL_MIN_OPS {
        2
    } else {
        1
    };
    let mut out = [(0, 0); 3];
    let mut start = 0;
    for s in 0..shards {
        let rem = total - start;
        let parts_left = shards - s;
        let take = rem.div_ceil(parts_left);
        out[s] = (start, start + take);
        start += take;
    }
    out
}

/// Whether `host.device` supports enhanced barriers (`ID3D12Device10` /
/// `ID3D12GraphicsCommandList7::Barrier`) needed for multi-run COPY lists.
pub(super) fn supports_enhanced_barriers(host: &Host) -> bool {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    *ENHANCED.get_or_init(|| host.device.cast::<ID3D12Device10>().is_ok())
}

/// Records `ops` into one COPY command list opened on the calling thread's
/// `COPY` command allocator, closes it, and returns `(Small, ID3D12CommandList, counts)`.
pub(super) fn record_shard(host: &Host, copies: &[CopyRef<'_>], ops: &[Op]) -> ShardOutput {
    let Some((lease, list)) = host.copy_list() else {
        fail(format_args!("no list for the copy queue"));
    };
    let needs_barrier = ops.iter().any(|op| op.barrier_before);
    let list7 = if needs_barrier {
        Some(list.cast::<ID3D12GraphicsCommandList7>()?)
    } else {
        None
    };
    let global = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
    };
    let mut local = [0u64; 2 * COPY_CLASSES];
    // SAFETY: `list` is open on this thread's COPY allocator; `copies` holds
    // valid live D3D12 buffers kept alive until the submission completes.
    unsafe {
        for op in ops {
            if op.barrier_before {
                list7.as_ref().expect("enhanced barrier list checked").Barrier(&[group]);
            }
            let c = &copies[op.copy_idx as usize];
            list.CopyBufferRegion(c.to, c.at, c.from, c.offset, op.len);
            local[2 * c.class as usize] += 1;
            local[2 * c.class as usize + 1] += op.len;
        }
        list.Close()?;
    }
    lease.closed();
    let cmd = list.cast::<ID3D12CommandList>()?;
    Ok(((lease, list), cmd, local))
}

/// Records `ops` in parallel across the submit thread and up to 2 worker
/// recorders, returning the closed lists in exact planned shard order.
pub(super) fn record_all(
    host: &Host,
    copies: &[CopyRef<'_>],
    ops: &[Op],
) -> windows::core::Result<(Vec<Small>, Vec<Option<ID3D12CommandList>>, [u64; 2 * COPY_CLASSES])> {
    let ranges = partition_ranges(ops.len());
    let active: Vec<(usize, usize)> = ranges.into_iter().filter(|&(a, b)| a < b).collect();
    debug_assert!(active.len() >= 2 && active.len() <= 3);

    let workers = pool();
    let worker_count = active.len() - 1;
    let copies_ptr = copies.as_ptr().cast::<CopyRef<'static>>();
    let mut guard = JoinGuard { dispatched: 0, workers };
    for w in 0..worker_count {
        let (a, b) = active[w];
        workers[w].dispatch(Job {
            host: host as *const Host,
            copies_ptr,
            copies_len: copies.len(),
            ops_ptr: ops[a..b].as_ptr(),
            ops_len: b - a,
        });
        guard.dispatched = w + 1;
    }

    // Submit thread records the final shard concurrently with the workers.
    let (sa, sb) = active[worker_count];
    let tail_out = record_shard(host, copies, &ops[sa..sb]);
    let worker_outs = guard.take_all();

    let mut smalls = Vec::with_capacity(active.len());
    let mut cmds = Vec::with_capacity(active.len());
    let mut total = [0u64; 2 * COPY_CLASSES];
    // Collect worker results in exact shard order [0..worker_count], then tail.
    let worker_iter = worker_outs.into_iter().take(worker_count).flatten();
    for out in worker_iter.chain(std::iter::once(tail_out)) {
        let (small, cmd, local) = out?;
        smalls.push(small);
        cmds.push(Some(cmd));
        for (dst, src) in total.iter_mut().zip(local) {
            *dst += src;
        }
    }
    Ok((smalls, cmds, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_ranges_preserves_exact_order_and_barriers() {
        for total in [1, 50, 191, 192, 193, 383, 384, 385, 1157, 4096] {
            let ops: Vec<Op> = (0..total)
                .map(|i| Op {
                    copy_idx: i as u32,
                    len: (i as u64 + 1) * 16,
                    barrier_before: i > 0 && i % 97 == 0,
                })
                .collect();
            let ranges = partition_ranges(total);
            let active: Vec<(usize, usize)> = ranges.into_iter().filter(|&(a, b)| a < b).collect();
            if total < PARALLEL_MIN_OPS {
                assert_eq!(active.len(), 1);
            } else if total < THREE_WAY_MIN_OPS {
                assert_eq!(active.len(), 2);
            } else {
                assert_eq!(active.len(), 3);
            }
            let reconstructed: Vec<Op> = active.iter().flat_map(|&(a, b)| ops[a..b].iter().copied()).collect();
            assert_eq!(reconstructed, ops);
        }
    }
}
