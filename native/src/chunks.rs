// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Result, ensure};
use futures_util::{Stream, StreamExt, stream};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const CHUNK: u64 = 512 * 1024;
// At most 12 MiB of distinct chunks in flight per transfer.
const MAX_IN_FLIGHT: usize = 24;

// Active HTTP range readers advertise where they are waiting. The scheduler
// fetches those chunks first so the FluxDown engine never sits idle waiting for
// an unrelated lane in the file.
#[derive(Default)]
pub struct Demand {
    next: AtomicU64,
    positions: Mutex<BTreeMap<u64, u64>>,
}

pub struct DemandReader {
    demand: Arc<Demand>,
    id: u64,
}

impl Demand {
    pub fn open(self: &Arc<Self>, pos: u64) -> DemandReader {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.positions.lock().unwrap().insert(id, pos);
        DemandReader {
            demand: Arc::clone(self),
            id,
        }
    }

    fn positions(&self) -> Vec<u64> {
        self.positions.lock().unwrap().values().copied().collect()
    }
}

impl DemandReader {
    pub fn update(&mut self, pos: u64) {
        if let Some(current) = self.demand.positions.lock().unwrap().get_mut(&self.id) {
            *current = pos;
        }
    }
}

impl Drop for DemandReader {
    fn drop(&mut self) {
        self.demand.positions.lock().unwrap().remove(&self.id);
    }
}

pub struct Plan {
    size: u64,
    missing: BTreeSet<i32>,
    count: usize,
    width: usize,
}

impl Plan {
    pub fn new(size: u64, ranges: &BTreeMap<u64, u64>, parallelism: usize) -> Result<Self> {
        let chunks = size.div_ceil(CHUNK) as usize;
        // Fresh downloads fetch every chunk. On resume, build an index of holes
        // once, before any new writes can merge the ranges.
        let mut missing = BTreeSet::new();
        if ranges.is_empty() {
            missing.extend(0..chunks as i32);
        } else {
            let mut cursor = 0;
            for (&start, &end) in ranges {
                ensure!(
                    start.is_multiple_of(CHUNK) && (end == size || end.is_multiple_of(CHUNK)),
                    "缓存分块不完整，请重试。"
                );
                missing.extend(cursor..(start / CHUNK) as i32);
                cursor = end.div_ceil(CHUNK) as i32;
            }
            missing.extend(cursor..chunks as i32);
            ensure!(!missing.is_empty(), "没有待下载的分块。");
        }
        let count = missing.len();
        let width = parallelism.clamp(1, MAX_IN_FLIGHT).min(count);
        Ok(Self {
            size,
            missing,
            count,
            width,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn fetch<'a, F, T>(
        &'a self,
        demand: &'a Demand,
        mut read: F,
    ) -> impl Stream<Item = (u64, T::Output)> + 'a
    where
        F: FnMut(i32, i32, usize) -> T + 'a,
        T: Future,
    {
        let mut remaining = self.missing.clone();
        let size = self.size;
        stream::iter(0..self.count)
            .map(move |_| {
                let index = pick(&mut remaining, demand);
                let offset = index as u64 * CHUNK;
                let len = CHUNK.min(size - offset) as usize;
                let response = read(index, CHUNK as i32, len);
                async move { (offset, response.await) }
            })
            .buffer_unordered(self.width)
    }
}

fn pick(remaining: &mut BTreeSet<i32>, demand: &Demand) -> i32 {
    let mut best: Option<(u64, i32)> = None;
    for pos in demand.positions() {
        let start = (pos / CHUNK).min(i32::MAX as u64) as i32;
        let Some(&candidate) = remaining.range(start..).next() else {
            continue;
        };
        let distance = (candidate - start) as u64;
        if best.map_or(true, |(d, c)| {
            distance < d || (distance == d && candidate < c)
        }) {
            best = Some((distance, candidate));
        }
    }
    let candidate = best
        .map(|(_, c)| c)
        .unwrap_or_else(|| *remaining.iter().next().expect("remaining chunk"));
    remaining.remove(&candidate);
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn slow_first_chunk_does_not_block_other_chunks() -> Result<()> {
        let plan = Plan::new(10 * CHUNK + 19, &BTreeMap::new(), 3)?;
        let demand = Demand::default();
        let pending = Cell::new(0);
        let peak = Cell::new(0);
        let mut offsets = plan
            .fetch(&demand, |index, _, _| async move {
                if index == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .map(|(pos, _)| pos / CHUNK)
            .collect::<Vec<_>>()
            .await;
        offsets.sort_unstable();
        assert_eq!(offsets, (0..11).collect::<Vec<_>>());
        plan.fetch(&demand, |_, _, _| async {
            pending.set(pending.get() + 1);
            peak.set(peak.get().max(pending.get()));
            tokio::task::yield_now().await;
            pending.set(pending.get() - 1);
        })
        .collect::<Vec<_>>()
        .await;
        assert_eq!(peak.get(), 3);
        Ok(())
    }

    #[test]
    fn demand_prefetches_from_each_reader_position() -> Result<()> {
        let demand = Arc::new(Demand::default());
        let first = demand.open(0);
        let _second = demand.open(100 * CHUNK);
        let mut remaining: BTreeSet<i32> = (0..200).collect();
        let picked = (0..6)
            .map(|_| pick(&mut remaining, &demand))
            .collect::<Vec<_>>();
        assert_eq!(picked, [0, 100, 1, 101, 2, 102]);
        drop(first);
        let mut remaining: BTreeSet<i32> = (0..200).collect();
        assert_eq!(pick(&mut remaining, &demand), 100);
        let mut reader = demand.open(150 * CHUNK);
        let mut remaining: BTreeSet<i32> = (0..200).collect();
        assert_eq!(pick(&mut remaining, &demand), 100);
        reader.update(50 * CHUNK);
        let mut remaining: BTreeSet<i32> = (0..200).collect();
        assert_eq!(pick(&mut remaining, &demand), 50);
        drop(reader);
        Ok(())
    }

    #[test]
    fn first_batch_covers_unaligned_windows_after_a_split() {
        let size = 3_014_847_451u64;
        let starts = [0, 753_711_862, 1_130_567_793, 1_507_423_725, 2_261_135_588];
        let demand = Arc::new(Demand::default());
        let _readers = starts.map(|pos| demand.open(pos));
        let mut remaining: BTreeSet<_> = (0..size.div_ceil(CHUNK) as i32).collect();
        let first_batch: BTreeSet<_> = (0..MAX_IN_FLIGHT)
            .map(|_| pick(&mut remaining, &demand))
            .collect();
        for pos in starts {
            let end = pos + crate::relay::RANGE_WINDOW;
            for index in pos / CHUNK..end.div_ceil(CHUNK) {
                assert!(
                    first_batch.contains(&(index as i32)),
                    "missing chunk {index}"
                );
            }
        }
    }

    #[tokio::test]
    async fn single_reader_gets_sequential_prefetch() -> Result<()> {
        let plan = Plan::new(200 * CHUNK, &BTreeMap::new(), 4)?;
        let demand = Arc::new(Demand::default());
        let _reader = demand.open(100 * CHUNK);
        let mut offsets = plan
            .fetch(&demand, |index, _, _| async move { index })
            .take(4)
            .map(|(pos, _)| (pos / CHUNK) as i32)
            .collect::<Vec<_>>()
            .await;
        offsets.sort_unstable();
        assert_eq!(offsets, [100, 101, 102, 103]);
        Ok(())
    }

    #[tokio::test]
    async fn resume_skips_noncontiguous_chunks_and_short_tail() -> Result<()> {
        let size = 5 * CHUNK + 19;
        let ranges = BTreeMap::from([(CHUNK, 3 * CHUNK), (5 * CHUNK, size)]);
        let plan = Plan::new(size, &ranges, 8)?;
        assert_eq!(plan.width(), 3);
        let demand = Demand::default();
        let mut rest = plan
            .fetch(&demand, |index, _, _| async move { index })
            .collect::<Vec<_>>()
            .await;
        rest.sort_unstable();
        assert_eq!(rest, [(0, 0), (3 * CHUNK, 3), (4 * CHUNK, 4)]);
        let tail = Plan::new(size, &BTreeMap::from([(0, 5 * CHUNK)]), 2)?;
        assert_eq!(
            tail.fetch(&demand, |_, _, len| async move { len })
                .next()
                .await,
            Some((5 * CHUNK, 19))
        );
        Ok(())
    }

    #[tokio::test]
    async fn bounds_and_large_offsets() -> Result<()> {
        let size = 4 << 30;
        let last = Plan::new(size, &BTreeMap::from([(0, size - CHUNK)]), 8)?;
        let demand = Demand::default();
        let (offset, index) = last
            .fetch(&demand, |index, _, _| async move { index })
            .next()
            .await
            .unwrap();
        assert_eq!((offset, index), ((size - CHUNK), 8191));
        assert!(Plan::new(size, &BTreeMap::from([(0, CHUNK + 1)]), 4).is_err());
        assert_eq!(
            Plan::new(size, &BTreeMap::new(), 512)?.width(),
            MAX_IN_FLIGHT
        );
        let single = Plan::new(size, &BTreeMap::new(), 1)?;
        assert_eq!(single.width(), 1);
        let (offset, index) = single
            .fetch(&demand, |index, _, _| async move { index })
            .next()
            .await
            .unwrap();
        assert_eq!((offset, index), (0, 0));
        Ok(())
    }
}
