//! 滑轨概览独立于主图视口，只保留低分辨率的有效覆盖及均值。

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use client::history::{HistoryCache, HistoryError, HistoryQuery};
use common::history_api::{Id, TailCursor, TimeRange};

use super::{
    aggregation::{self, ValidInterval},
    playback::{self, LivePoint, Playback},
    step::StepRun,
};

const DAY_MS: i64 = 86_400_000;
const MIN_QUERY_MS: i64 = 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Prefix {
    id: Id,
    offset: u64,
    current: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::views) struct OverviewPlan {
    store: Id,
    bucket: u64,
    days: BTreeMap<i32, Vec<Prefix>>,
    tails: Vec<(TimeRange, TailCursor)>,
}

impl OverviewPlan {
    pub(in crate::views) fn new(store: Id, query: &HistoryQuery) -> Option<Self> {
        let local = query.local_extent?;
        let (from, to) = query
            .summary
            .as_ref()
            .and_then(|summary| summary.range)
            .map_or((local.from, local.to), |range| {
                (local.from.min(range.from), local.to.max(range.to))
            });
        let bucket = aggregation::bucket_size(from.abs_diff(to) as f64, 640, usize::MAX);
        let mut days: BTreeMap<i32, Vec<Prefix>> = BTreeMap::new();
        for coverage in &query.coverage {
            if coverage.data_range.is_some() || coverage.gap_range.is_some() {
                days.entry(coverage.day).or_default().push(Prefix {
                    id: coverage.day_id,
                    offset: coverage.cached_through,
                    current: coverage.current,
                });
            }
        }
        for versions in days.values_mut() {
            versions.sort_unstable();
        }
        (!days.is_empty() || !query.tail_ranges.is_empty()).then_some(Self {
            store,
            bucket,
            days,
            tails: query.tail_ranges.clone(),
        })
    }

    fn same_day(&self, previous: &Self, day: i32) -> bool {
        self.store == previous.store
            && self.bucket == previous.bucket
            && [day.checked_sub(1), Some(day), day.checked_add(1)]
                .into_iter()
                .flatten()
                .all(|day| self.days.get(&day) == previous.days.get(&day))
    }
}

#[derive(Clone, Copy)]
struct Bin {
    from: i64,
    to: i64,
    weight: u64,
    sum: f64,
}

impl Bin {
    fn with_value(from: i64, to: i64, value: f32) -> Self {
        let weight = from.abs_diff(to);
        Self {
            from,
            to,
            weight,
            sum: f64::from(value) * weight as f64,
        }
    }

    fn combine(&mut self, next: Self) {
        self.from = self.from.min(next.from);
        self.to = self.to.max(next.to);
        self.weight += next.weight;
        self.sum += next.sum;
    }

    fn interval(self) -> ValidInterval {
        ValidInterval {
            from: self.from,
            to: self.to,
            value: (self.sum / self.weight as f64) as f32,
            break_before: false,
        }
    }
}

type Series = BTreeMap<i64, Bin>;
type Bins = [Series; 3];

pub(in crate::views) struct Overview {
    plan: OverviewPlan,
    days: BTreeMap<i32, Arc<Bins>>,
    full: Bins,
}

impl Overview {
    pub(in crate::views) fn store_id(&self) -> Id {
        self.plan.store
    }

    pub(in crate::views) fn plan(&self) -> &OverviewPlan {
        &self.plan
    }

    pub(in crate::views) async fn load(
        cache: HistoryCache,
        plan: OverviewPlan,
        previous: Option<Arc<Self>>,
    ) -> Result<Self, HistoryError> {
        let mut days = BTreeMap::new();
        let mut full = Bins::default();
        for &day in plan.days.keys() {
            let from = i64::from(day) * DAY_MS;
            let saved = previous
                .as_ref()
                .filter(|previous| plan.same_day(&previous.plan, day))
                .and_then(|previous| previous.days.get(&day));
            let bins = match saved {
                Some(saved) => saved.clone(),
                None => {
                    let mut bins = Bins::default();
                    read_range(
                        &cache,
                        (from, from + DAY_MS).into(),
                        plan.bucket,
                        &mut bins,
                        false,
                    )
                    .await?;
                    Arc::new(bins)
                }
            };
            for (out, day) in full.iter_mut().zip(bins.iter()) {
                for (&key, &part) in day {
                    out.entry(key)
                        .and_modify(|bin| bin.combine(part))
                        .or_insert(part);
                }
            }
            days.insert(day, bins);
        }
        // 未封存样本独立于主图视口。尾部变化只重读其所在的小窗口，复用封存日的汇总。
        for &(range, _) in &plan.tails {
            // 从可能延伸到尾部的前驱开始，右端覆盖最后一个采样的完整周期。
            let range = (
                range.from.saturating_sub(180_000),
                range.to.saturating_add(60_000),
            )
                .into();
            read_range(&cache, range, plan.bucket, &mut full, true).await?;
        }
        Ok(Self { plan, days, full })
    }
}

/// 进度条只缓存当前可见通道的低分辨率时间桶。
#[derive(Default)]
pub(super) struct NavigatorCache {
    bins: Series,
    width: u64,
    channel: usize,
    head: Option<(u64, i64)>,
    tail: Option<(u64, i64)>,
}

impl NavigatorCache {
    pub(super) fn runs(
        &mut self,
        index: usize,
        extent: TimeRange,
        overview: Option<&Overview>,
        live: &VecDeque<LivePoint>,
    ) -> Vec<StepRun> {
        let ideal =
            aggregation::bucket_size(extent.from.abs_diff(extent.to) as f64, 640, usize::MAX);
        // 在线记录暂停时，概览的原始桶宽可能仍然很小。以整倍数合并，避免实时桶无限增长。
        let base = overview.map_or(ideal, |overview| overview.plan.bucket);
        let width = base * extent.from.abs_diff(extent.to).div_ceil(1280 * base).max(1);
        let head = live.front().map(|p| (p.epoch, p.at));
        let tail = live.back().map(|p| (p.epoch, p.at));
        let bucket_start = |at: i64| at.div_euclid(width as i64) * width as i64;
        let mut range = extent;
        if index == self.channel
            && width == self.width
            && let (Some((epoch, at)), Some((new_epoch, _))) = (self.tail, tail)
            && epoch == new_epoch
            && let (Some((first_epoch, first)), Some((next_epoch, next))) = (self.head, head)
            && first_epoch == next_epoch
        {
            // 追加会改变前一阶梯的终点，环形队列淘汰还会改变首桶的权重。
            range.from = bucket_start(at).max(extent.from);
            if first != next {
                let from = bucket_start(first).max(extent.from);
                let to = (bucket_start(next) + width as i64).min(range.from);
                if from < to {
                    self.rebuild(index, (from, to).into(), width, overview, live);
                }
            }
            self.bins
                .retain(|_, bin| bin.to > extent.from && bin.from < extent.to);
        } else {
            self.bins.clear();
        }
        self.rebuild(index, range, width, overview, live);
        self.head = head;
        self.width = width;
        self.channel = index;
        self.tail = tail;
        aggregation::covered_runs(
            self.bins.values().copied().map(Bin::interval),
            aggregation::RAW,
        )
    }

    fn rebuild(
        &mut self,
        index: usize,
        range: TimeRange,
        width: u64,
        overview: Option<&Overview>,
        live: &VecDeque<LivePoint>,
    ) {
        let first = range.from.div_euclid(width as i64);
        let last = (range.to - 1).div_euclid(width as i64);
        self.bins.retain(|key, _| *key < first || *key > last);
        if let Some(overview) = overview {
            let base = overview.plan.bucket as i64;
            let start = range.from.div_euclid(base);
            let end = (range.to - 1).div_euclid(base);
            for bin in overview.full[index].range(start..=end).map(|(_, v)| *v) {
                self.bins
                    .entry(bin.from.div_euclid(width as i64))
                    .and_modify(|old| old.combine(bin))
                    .or_insert(bin);
            }
        }
        let mut push = |interval| add(&mut self.bins, interval, width, overview.is_some());
        if live.front().map(|p| p.epoch) == live.back().map(|p| p.epoch) {
            playback::live_intervals(live, range, index).for_each(push);
        } else {
            let mut merged = playback::merge(None, live, range);
            merged.series[index].drain(..).for_each(&mut push);
        }
    }
}

async fn read_range(
    cache: &HistoryCache,
    range: TimeRange,
    bucket: u64,
    bins: &mut Bins,
    include_tail: bool,
) -> Result<(), HistoryError> {
    let mut pending = vec![range];
    while let Some(range) = pending.pop() {
        let query = cache.query_overview(range, include_tail).await?;
        if query.truncated && range.to - range.from > MIN_QUERY_MS {
            // 密集日期按时间平分，避免只显示首先读到的部分。
            let middle = range.from + (range.to - range.from) / 2;
            pending.push((middle, range.to).into());
            pending.push((range.from, middle).into());
            continue;
        }
        let merged = tokio::task::spawn_blocking(move || {
            let playback = Playback::new(query, Some(range));
            playback::merge(Some(&playback), &VecDeque::new(), range)
        })
        .await?;
        for (out, intervals) in bins.iter_mut().zip(merged.series) {
            for interval in intervals {
                add(out, interval, bucket, include_tail);
            }
        }
    }
    Ok(())
}

fn add(bins: &mut Series, interval: ValidInterval, width: u64, uncovered_only: bool) {
    let width = i128::from(width.max(1));
    let mut from = interval.from;
    while from < interval.to {
        let key = i128::from(from).div_euclid(width);
        let to = ((key + 1) * width).min(i128::from(interval.to)) as i64;
        let key = key as i64;
        if let Some(bin) = bins.get_mut(&key) {
            if uncovered_only {
                if from < bin.from {
                    bin.combine(Bin::with_value(from, to.min(bin.from), interval.value));
                }
                if to > bin.to {
                    bin.combine(Bin::with_value(from.max(bin.to), to, interval.value));
                }
            } else {
                bin.combine(Bin::with_value(from, to, interval.value));
            }
        } else {
            bins.insert(key, Bin::with_value(from, to, interval.value));
        }
        from = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::history::LocalCoverage;

    #[test]
    fn overview_plan_uses_all_cached_days_even_when_detail_samples_are_empty() {
        let coverage = [4, 9].map(|day| {
            let from = i64::from(day) * DAY_MS;
            LocalCoverage {
                day,
                day_id: [day as u8; 16],
                cached_through: 1024,
                published_through: None,
                data_range: Some((from, from + 1000).into()),
                gap_range: None,
                durable: true,
                current: false,
            }
        });
        let query = HistoryQuery {
            local_extent: Some((4 * DAY_MS, 9 * DAY_MS + 1000).into()),
            coverage: coverage.into(),
            ..HistoryQuery::default()
        };
        let plan = OverviewPlan::new([0; 16], &query).unwrap();
        assert_eq!(plan.days.keys().copied().collect::<Vec<_>>(), [4, 9]);
    }

    #[test]
    fn older_cached_overview_and_live_tail_render_without_bridging_empty_buckets() {
        let mut full = Bins::default();
        let interval = |from, to, value| ValidInterval {
            from,
            to,
            value,
            break_before: false,
        };
        add(&mut full[0], interval(5, 10, 0.4), 10, false);
        add(&mut full[0], interval(20, 25, 0.6), 10, false);
        let overview = Overview {
            plan: OverviewPlan {
                store: [0; 16],
                bucket: 10,
                days: BTreeMap::new(),
                tails: Vec::new(),
            },
            days: BTreeMap::new(),
            full,
        };
        let mut live = VecDeque::new();
        for (at, value) in [(20, 100.), (25, 80.), (30, 100.)] {
            point(at, value).append_to(&mut live);
        }
        let runs = NavigatorCache::default().runs(0, (0, 35).into(), Some(&overview), &live);
        let at = |time| StepRun::reading_at(&runs, time).map(|reading| reading.value);
        assert_eq!(at(6.), Some(0.4));
        assert_eq!(at(15.), None);
        assert!((at(25.).unwrap() - 0.7).abs() <= f32::EPSILON);
        assert_eq!(at(34.), Some(1.));
        assert_eq!(at(36.), None);
    }

    fn point(at: i64, value: f32) -> LivePoint {
        let id = common::SampleIdentity {
            session_id: [1; 16],
            sample_seq: at as u64,
        };
        LivePoint::new(at, id, 5, [Some(value); 3])
    }

    #[test]
    fn tail_is_part_of_overview_even_when_the_detail_window_is_elsewhere() {
        let range = (DAY_MS, DAY_MS + 8_000).into();
        let cursor = TailCursor {
            wal_generation: [1; 16],
            offset: 80,
            through: 80,
        };
        let mut query = HistoryQuery {
            local_extent: Some(range),
            tail_ranges: vec![(range, cursor)],
            ..Default::default()
        };
        let first = OverviewPlan::new([1; 16], &query).unwrap();
        query.tail_ranges[0].1.through += 1;
        let second = OverviewPlan::new([1; 16], &query).unwrap();
        assert!(first != second);
        assert!(first.same_day(&second, 1));
    }

    #[test]
    fn evicting_live_points_reweights_the_first_bucket_with_and_without_older_history() {
        for start in [Some(-500), None] {
            let mut live = VecDeque::new();
            let mut cache = NavigatorCache::default();
            for i in 0..60 {
                let at = i * 101;
                point(at, (i * 7 % 100) as f32).append_to(&mut live);
                if live.len() > 15 {
                    live.pop_front();
                }
                let extent = (start.unwrap_or(live[0].at), at + 1).into();
                let cached = cache.runs(0, extent, None, &live);
                let full = NavigatorCache::default().runs(0, extent, None, &live);
                for t in (extent.from..extent.to).step_by(29) {
                    assert_eq!(
                        StepRun::reading_at(&cached, t as f64),
                        StepRun::reading_at(&full, t as f64)
                    );
                }
            }
        }
    }

    #[test]
    fn incremental_overview_matches_full_rebuild_across_bucket_edges() {
        let mut live = VecDeque::new();
        let mut cache = NavigatorCache::default();
        for at in [10, 155, 488, 525, 830, 1025, 1140, 1538] {
            point(at, (at % 100) as f32).append_to(&mut live);
            let extent = (10, at + 1).into();
            let runs = cache.runs(0, extent, None, &live);
            let full = NavigatorCache::default().runs(0, extent, None, &live);
            for t in (0..at + 10).step_by(33) {
                assert_eq!(
                    StepRun::reading_at(&runs, t as f64),
                    StepRun::reading_at(&full, t as f64)
                );
            }
        }
    }
}
