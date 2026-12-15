//! 监控页的趋势图：滚轮缩放、下方进度条平移、悬停读数。
//!
//! 交互与时机对齐 Argus 的 history 页：视口有目标窗口和正在缓动的窗口
//! （`viewport`），进度条是画布上的「窗口框」（`navigator`），缩放以指针下的
//! 时刻为不动点、并暂停实时跟随。

mod aggregation;
mod axis;
mod navigator;
mod overview;
mod playback;
mod status;
mod step;
mod viewport;

use self::navigator::{Brush, NavigatorExtent};
pub(super) use self::overview::{Overview, OverviewPlan};
pub(crate) use self::playback::LivePoint;
pub(super) use self::playback::Playback;
use self::playback::{Band, Mark};
use self::step::{StepReading, StepSeries, paint_steps, value_y};
use self::viewport::{FAST, SLOW, TickLabels, Viewport, date_time};
use client::history::HistoryQuery;
use common::{SystemInfo, history_api::TimeRange};
use gpui_kit::base::StyledExt;
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const SERIES: [&str; 3] = ["CPU", "内存", "GPU"];

const AXIS_GUTTER: f32 = 46.;

pub(crate) fn series_colors(cx: &App) -> [Hsla; SERIES.len()] {
    let theme = cx.theme();
    [theme.chart_1, theme.chart_2, theme.chart_3]
}

/// 滚轮每像素的缩放比：Argus 的 history 页取 1.0018，一个标准滚轮约 1.24 倍。
const ZOOM_RATE: f64 = 1.0018;
/// Shift+滚轮平移时，多少像素走完一个窗口。
const PAN_PIXELS_PER_WINDOW: f64 = 600.;
/// 保留的采样上限，决定缩到最小时能看到多远的历史。
const MAX_SAMPLES: usize = 200_000;

#[derive(Clone, Copy)]
struct Timeline {
    from: f64,
    to: f64,
    started: Instant,
    duration: Duration,
}

impl Timeline {
    fn at(self, now: Instant) -> f64 {
        if self.duration.is_zero() {
            return self.to;
        }
        let fraction = (now.saturating_duration_since(self.started).as_secs_f64()
            / self.duration.as_secs_f64())
        .min(1.);
        self.from + (self.to - self.from) * fraction
    }

    fn resting(at: f64, now: Instant) -> Self {
        Self {
            from: at,
            to: at,
            started: now,
            duration: Duration::ZERO,
        }
    }

    fn advance(self, target: i64, now: Instant, interval: Duration) -> Self {
        Self {
            from: self.at(now),
            to: target as f64,
            started: now,
            duration: interval,
        }
    }
}

/// 曲线已经为哪段窗口构建过，避免每帧重建。
#[derive(Clone, Copy)]
struct Built {
    start: f64,
    end: f64,
    bucket: u64,
}

/// 同一 epoch 内时间戳有序。环形缓冲区的两个物理切片分别处理，避免移动采样。
fn live_segments(live: &VecDeque<LivePoint>) -> impl Iterator<Item = &[LivePoint]> {
    let (head, tail) = live.as_slices();
    [head, tail].into_iter().flat_map(|mut points| {
        std::iter::from_fn(move || {
            let first = points.first()?;
            let len = if points.last()?.epoch == first.epoch {
                points.len()
            } else {
                points.partition_point(|point| point.epoch == first.epoch)
            };
            let (segment, rest) = points.split_at(len);
            points = rest;
            Some(segment)
        })
    })
}

fn visible_live_count(live: &VecDeque<LivePoint>, range: TimeRange) -> usize {
    live_segments(live)
        .map(|segment| {
            let first = segment.partition_point(|point| point.at < range.from);
            segment[first..].partition_point(|point| point.at < range.to)
        })
        .sum()
}

pub(crate) struct TrendPlot {
    live: VecDeque<LivePoint>,
    live_extent: Option<(i64, i64)>,
    stored: Option<Playback>,
    stored_anchor: Option<i64>,
    bands: Rc<[Band]>,
    marks: Rc<[Mark]>,
    axis: axis::PercentAxis,
    ticks: TickLabels,
    steps: Rc<[StepSeries; 3]>,
    /// 进度条上整段历史的概览。
    nav_runs: Option<(usize, Rc<StepSeries>)>,
    nav_history: Option<Arc<Overview>>,
    nav_cache: overview::NavigatorCache,
    timeline: Option<Timeline>,
    view: Viewport,
    interval_ms: Option<u64>,
    visible: [bool; 3],
    /// 指针在画布上的位置（窗口坐标）：竖线钉在这个像素上，时刻每帧按窗口重算。
    hover: Option<(Pixels, Pixels)>,
    drag: Option<Brush>,
    nav_extent: NavigatorExtent,
    nav_cursor: CursorStyle,
    chart_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    nav_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    built: Option<Built>,
}

impl TrendPlot {
    pub(crate) fn new(_: &mut Context<Self>) -> Self {
        Self {
            live: VecDeque::new(),
            live_extent: None,
            stored: None,
            stored_anchor: None,
            bands: Rc::from([]),
            marks: Rc::from([]),
            axis: Default::default(),
            ticks: TickLabels::default(),
            steps: Default::default(),
            nav_runs: None,
            nav_history: None,
            nav_cache: Default::default(),
            timeline: None,
            view: Viewport::default(),
            interval_ms: Some(1000),
            visible: [true; 3],
            hover: None,
            drag: None,
            nav_extent: NavigatorExtent::default(),
            nav_cursor: CursorStyle::PointingHand,
            chart_bounds: Rc::new(Cell::new(None)),
            nav_bounds: Rc::new(Cell::new(None)),
            built: None,
        }
    }

    pub(crate) fn record_live(
        &mut self,
        info: &SystemInfo,
        values: [Option<f32>; 3],
        cx: &mut Context<Self>,
    ) {
        let Ok(at) = i64::try_from(info.timestamp) else {
            return;
        };
        self.extend_live(
            [LivePoint::new(
                at,
                info.sample_identity,
                info.period_ms,
                values,
            )],
            cx,
        );
    }

    /// 一批样本只更新一次时钟、视口和绘图缓存。
    pub(crate) fn extend_live(
        &mut self,
        points: impl IntoIterator<Item = LivePoint>,
        cx: &mut Context<Self>,
    ) {
        let Some(interval) = self.interval_ms else {
            return;
        };
        let old_len = self.live.len();
        let previous = self.live.back().copied();
        for point in points {
            if point.append_to(&mut self.live) {
                let at = point.at;
                self.live_extent = Some(
                    self.live_extent
                        .map_or((at, at), |(first, last)| (first.min(at), last.max(at))),
                );
            }
        }
        if self.live.len() == old_len {
            return;
        }
        let evicted = self.live.len() > MAX_SAMPLES;
        if evicted {
            self.live.drain(..self.live.len() - MAX_SAMPLES);
            self.live_extent = live_segments(&self.live)
                .map(|segment| (segment[0].at, segment[segment.len() - 1].at))
                .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)));
        }
        let latest = self.live.back().unwrap();
        let now = Instant::now();
        self.timeline = Some(match self.timeline {
            Some(timeline) if !latest.rollback && timeline.to <= latest.at as f64 => timeline
                .advance(
                    latest.at,
                    now,
                    Duration::from_millis(interval.saturating_add(100)),
                ),
            _ => Timeline::resting(latest.at as f64, now),
        });
        // 上一个阶梯的终点会被新采样修正。两者都在构建区间右侧时可复用定格的主图。
        if evicted
            || !self.built.is_some_and(|built| {
                previous.is_some_and(|old| old.epoch == latest.epoch && old.at as f64 >= built.end)
            })
        {
            self.built = None;
        }
        self.nav_runs = None;
        self.update_extent(self.clock(now, cx.reduce_motion()));
        cx.notify();
    }

    /// 清除持久化历史时保留实时样本。
    pub(crate) fn set_history(&mut self, query: HistoryQuery, cx: &mut Context<Self>) {
        self.set_overview(None, cx);
        self.set_prepared_history(Playback::new(query, self.history_range()), cx);
    }

    pub(super) fn set_overview(&mut self, overview: Option<Arc<Overview>>, cx: &mut Context<Self>) {
        self.nav_history = overview;
        self.nav_cache = Default::default();
        self.nav_runs = None;
        cx.notify();
    }

    pub(super) fn set_prepared_history(&mut self, stored: Playback, cx: &mut Context<Self>) {
        self.stored_anchor = stored
            .latest
            .or_else(|| {
                self.stored_anchor.filter(|at| {
                    stored
                        .extent
                        .is_some_and(|extent| extent.from <= *at && *at <= extent.to)
                })
            })
            .or_else(|| stored.extent.map(|extent| extent.to));
        let old_span = self.data_span();
        self.stored = Some(stored);
        self.built = None;
        if self.data_span() != old_span {
            self.nav_runs = None;
        }
        self.update_extent(self.clock(Instant::now(), cx.reduce_motion()));
        cx.notify();
    }

    pub(crate) fn set_history_window(&mut self, window_ms: u64, cx: &mut Context<Self>) {
        self.view.set_default_span(window_ms as f64);
        cx.notify();
    }

    /// 后台查询使用目标窗口；缓存解码器另外保留两边相邻段的样本。
    pub(crate) fn history_range(&self) -> Option<TimeRange> {
        self.data_span()?;
        let (a, b) = self.view.target();
        // 跳转时无需下载缓动起点到目标窗口之间的所有日期。
        Some(aligned_range(
            a,
            b,
            self.bucket_for(a, b, self.chart_width()),
        ))
    }

    pub(crate) fn set_interval(&mut self, interval_ms: Option<u64>, cx: &mut Context<Self>) {
        let was_paused = self.interval_ms.is_none();
        self.interval_ms = interval_ms;
        let now = Instant::now();
        if let Some(timeline) = self.timeline {
            if interval_ms.is_none() {
                let at = if cx.reduce_motion() {
                    timeline.to
                } else {
                    timeline.at(now)
                };
                self.timeline = Some(Timeline::resting(at, now));
            } else if let (true, Some(milliseconds), Some(latest)) = (
                was_paused,
                interval_ms,
                self.live.back().map(|point| point.at),
            ) {
                self.timeline =
                    Some(timeline.advance(latest, now, Duration::from_millis(milliseconds)));
            }
        }
        cx.notify();
    }

    pub(crate) fn set_visible(&mut self, index: usize, visible: bool, cx: &mut Context<Self>) {
        self.visible[index] = visible;
        self.nav_runs = None;
        cx.notify();
    }

    /// 正在跟随的那一帧的时刻：采样之间按时间插值，减少动画时直接用目标。
    fn clock(&self, now: Instant, reduced_motion: bool) -> f64 {
        match self.timeline {
            Some(timeline) if reduced_motion => timeline.to,
            Some(timeline) => timeline.at(now),
            None => self.stored_anchor.map_or(0., |at| at as f64),
        }
    }

    fn data_span(&self) -> Option<(f64, f64)> {
        let live = self.live_extent.map(|(a, b)| (a as f64, b as f64));
        let stored = self
            .stored
            .as_ref()
            .and_then(|data| data.extent)
            .map(|extent| (extent.from as f64, extent.to as f64));
        [live, stored]
            .into_iter()
            .flatten()
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
    }

    fn update_extent(&mut self, clock: f64) {
        if let Some((first, last)) = self.data_span() {
            self.view.extend_history(first, last, clock);
        }
    }

    fn interactive(&self) -> bool {
        self.data_span().is_some_and(|(first, last)| last > first)
    }

    fn chart_width(&self) -> f32 {
        self.chart_bounds
            .get()
            .map_or(740., |bounds| f32::from(bounds.size.width))
    }

    fn chart_fraction(&self, x: Pixels) -> Option<f32> {
        let bounds = self.chart_bounds.get()?;
        (bounds.size.width > px(0.))
            .then(|| ((x - bounds.left()) / bounds.size.width).clamp(0., 1.))
    }

    /// 竖线画在哪个位置、读的是哪个时刻。
    fn hover_mapping(&self) -> Option<(f32, f64)> {
        let (x, _) = self.hover?;
        let fraction = self.chart_fraction(x)?;
        let (start, end) = self.view.shown();
        Some((fraction, start + (end - start) * f64::from(fraction)))
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(20.));
        let (dx, dy) = (f64::from(delta.x), f64::from(delta.y));
        if !self.interactive()
            || self.drag.is_some()
            || (dy == 0. && (!event.modifiers.shift || dx == 0.))
        {
            return;
        }
        cx.stop_propagation();
        if event.modifiers.shift {
            let span = self.view.span();
            let step = if dx != 0. { dx } else { dy };
            self.view.pan(-span * step / PAN_PIXELS_PER_WINDOW, FAST);
        } else if let Some(fraction) = self.chart_fraction(event.position.x) {
            self.view
                .zoom_at(ZOOM_RATE.powf(-dy), f64::from(fraction), FAST);
        }
        cx.notify();
    }

    fn hover_at(&mut self, x: Pixels, y: Pixels, cx: &mut Context<Self>) {
        let hover = self
            .chart_bounds
            .get()
            .filter(|bounds| {
                (bounds.left()..=bounds.right()).contains(&x)
                    && (bounds.top()..=bounds.bottom()).contains(&y)
            })
            .map(|_| (x, y));
        if self.hover != hover {
            self.hover = hover;
            cx.notify();
        }
    }

    pub(crate) fn clear_hover(&mut self, cx: &mut Context<Self>) {
        if self.hover.take().is_some() {
            cx.notify();
        }
    }

    /// 双击图表：回到默认窗口并恢复跟随。
    fn reset_view(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        self.view.reset(SLOW);
        cx.notify();
    }

    /// 「实时」按钮：回到跟随最新读数。
    fn resume_live(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.view.go_latest(SLOW);
        cx.notify();
    }

    /// 缩放到密集历史时，根据屏幕宽度选时间桶；平移时复用已构建的范围。
    fn bucket_for(&self, a: f64, b: f64, width: f32) -> u64 {
        let target = (width / 2.6).round().clamp(60., 640.) as usize;
        let range: TimeRange = (a.floor() as i64, (b.floor() as i64).saturating_add(1)).into();
        let stored = self
            .stored
            .as_ref()
            .map_or(0, |stored| stored.visible_count(range));
        // 尾段常与实时样本重复，不能把同一段采样密度计算两次。
        let visible = stored.max(visible_live_count(&self.live, range));
        aggregation::bucket_size((b - a).max(1.), target, visible)
    }

    fn sync_steps(&mut self, width: f32) {
        let (a, b) = self.view.shown();
        let bucket = self.bucket_for(a, b, width);
        if self
            .built
            .is_none_or(|built| bucket != built.bucket || a < built.start || b > built.end)
        {
            self.rebuild(bucket);
        }
    }

    fn rebuild(&mut self, bucket: u64) {
        let (a, b) = self.view.shown();
        let range = aligned_range(a, b, bucket);
        let (start, end) = (range.from as f64, range.to as f64);
        let merged = playback::merge(self.stored.as_ref(), &self.live, range);
        self.steps = Rc::new(
            merged
                .series
                .map(|series| StepSeries::new(aggregation::covered_runs(series, bucket))),
        );
        self.bands = merged.bands.into();
        self.marks = merged.marks.into();
        self.built = Some(Built { start, end, bucket });
    }

    fn sync_overview(&mut self) {
        if self.nav_runs.is_none()
            && let Some((first, last)) = self.data_span()
            && let Some(index) = self.visible.iter().position(|visible| *visible)
        {
            let extent = (first.floor() as i64, (last.ceil() as i64).saturating_add(1)).into();
            let runs = self
                .nav_cache
                .runs(index, extent, self.nav_history.as_deref(), &self.live);
            self.nav_runs = Some((index, Rc::new(StepSeries::new(runs))));
        }
    }

    /// 指针处的读数浮层：时刻 + 各条可见曲线的当前值。
    fn tooltip(
        &self,
        at: f64,
        values: [Option<StepReading>; SERIES.len()],
        annotation: Option<String>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (x, y) = self.hover?;
        let bounds = self.chart_bounds.get()?;
        let colors = series_colors(cx);
        let bucket = self.built.map_or(aggregation::RAW, |built| built.bucket);
        let time = date_time(at, true);
        let header = match bucket {
            aggregation::RAW => time,
            60_000.. => format!("{time} · {} 分钟均值", bucket as f64 / 60_000.),
            _ => format!("{time} · {} 秒均值", bucket as f64 / 1_000.),
        };
        let mut rows = Vec::new();
        rows.push(
            div()
                .text_size(px(11.))
                .text_color(cx.theme().muted_foreground)
                .child(header),
        );
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                rows.push(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .text_xs()
                        .child(div().w(px(9.)).h(px(2.)).rounded_full().bg(colors[index]))
                        .child(
                            div()
                                .flex_1()
                                .text_color(cx.theme().muted_foreground)
                                .child(SERIES[index]),
                        )
                        .child(
                            div()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(match value.mean {
                                    Some(mean) => format!(
                                        "{:.1}% · 有效 {}",
                                        value.value * 100.,
                                        status::duration(mean.valid_ms)
                                    ),
                                    None => format!("{:.1}%", value.value * 100.),
                                }),
                        ),
                );
            }
        }
        let annotated = annotation.is_some();
        if let Some(annotation) = annotation {
            rows.push(div().text_xs().child(annotation));
        }
        if rows.len() == 1 {
            return None;
        }

        let width = if annotated {
            242.
        } else if bucket == aggregation::RAW {
            136.
        } else {
            212.
        };
        let height = 16. + 18. * rows.len() as f32;
        let chart_width = f32::from(bounds.size.width);
        let chart_height = f32::from(bounds.size.height);
        let pointer_x = f32::from(x - bounds.left());
        let pointer_y = f32::from(y - bounds.top());
        // 靠近右边缘时翻到指针左侧，上下都留在图内。
        let left = if pointer_x + width + 14. > chart_width {
            (pointer_x - width - 14.).max(0.)
        } else {
            pointer_x + 14.
        };
        let top = (pointer_y - height * 0.5).clamp(2., (chart_height - height - 2.).max(2.));

        Some(
            v_flex()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border.opacity(0.65))
                .bg(cx.theme().popover)
                .p_2()
                .gap_1()
                .children(rows)
                .into_any_element(),
        )
    }

    /// 开发用：在图上放一个假的指针位置，核对读数浮层。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_hover(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some(bounds) = self.chart_bounds.get() {
            self.hover = Some((
                bounds.left() + bounds.size.width * x,
                bounds.top() + bounds.size.height * y,
            ));
            cx.notify();
        }
    }

    /// 开发用：把视口缩放到一段历史里，核对冻结态的画面。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_zoom(&mut self, factor: f64, cx: &mut Context<Self>) {
        self.view.zoom_at(factor, 0.35, SLOW);
        cx.notify();
    }
}

/// UTC 整桶范围另留缓冲；余数按欧几里得定义计算，兼顾纪元前时间。
fn aligned_range(a: f64, b: f64, bucket: u64) -> TimeRange {
    let width = i128::from(bucket.max(1));
    let margin = ((b - a) * 0.1).ceil().max(width as f64);
    let from = i128::from((a - margin).floor() as i64);
    let to = i128::from((b + margin).ceil() as i64);
    let limit = |value: i128| value.clamp(i64::MIN.into(), i64::MAX.into()) as i64;
    (
        limit(from.div_euclid(width) * width),
        limit((to - 1).div_euclid(width) * width + width),
    )
        .into()
}

impl Render for TrendPlot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let reduced_motion = cx.reduce_motion();
        let clock = self.clock(now, reduced_motion);
        self.update_extent(clock);
        let tweening = self.view.advance(now, !reduced_motion);
        // 定格后仅在采样、交互或短暂过渡时重绘，不再跟着播放时钟持续刷新。
        let flowing = self.view.following()
            && self.interval_ms.is_some()
            && !reduced_motion
            && self.timeline.is_some_and(|timeline| clock < timeline.to);
        let navigating = self.drag.is_none()
            && self.data_span().is_some()
            && self
                .nav_extent
                .advance(self.view.extent(), now, !reduced_motion);
        let chart_bounds = self.chart_bounds.clone();
        let measured_width = self.chart_width();
        self.sync_steps(measured_width);
        self.sync_overview();
        let (start, end) = self.view.shown();
        let span = (end - start).max(1.);
        let visible = self.visible;
        let peak = self
            .steps
            .iter()
            .zip(visible)
            .filter(|(_, show)| *show)
            .filter_map(|(series, _)| series.peak_in((start, end)))
            .reduce(f32::max);
        let (axis_top, axis_marks, axis_moving) = self.axis.update(peak, now, !reduced_motion);
        // 失焦时 GPUI 只把帧率降到 30 fps；趋势图不需要在后台持续动画，
        // 保留采样触发的单帧刷新即可。
        if (tweening || flowing || navigating || axis_moving)
            && window.is_visible()
            && window.is_window_active()
        {
            window.request_animation_frame();
        }
        let theme = cx.theme();
        let grid = theme.chart_grid;
        let marker_edge = theme.background.blend(theme.group_box);
        let colors = series_colors(cx);
        let muted = cx.theme().muted_foreground;
        let crosshair = muted.opacity(0.7);
        let chart = cx.weak_entity();
        let has_data = self.data_span().is_some();
        let hover = self
            .hover_mapping()
            .filter(|_| self.drag.is_none() && has_data);
        let hover_values = hover.map_or([None; SERIES.len()], |(_, at)| {
            std::array::from_fn(|index| {
                visible[index]
                    .then(|| self.steps[index].reading_at(at))
                    .flatten()
            })
        });
        let ticks = if has_data {
            self.ticks.for_window(start, end, measured_width, now)
        } else {
            Rc::default()
        };
        let fraction_at = move |at: f64| ((at - start) / span) as f32;
        let label_inset = (45. / measured_width.max(1.)).min(0.5);
        let tick_lines = ticks.clone();
        let sync = self.stored.as_ref().map(|stored| &stored.status);
        let annotation = hover.and_then(|(_, at)| {
            status::annotation(
                &self.bands,
                &self.marks,
                at,
                span * 5. / f64::from(measured_width.max(1.)),
                sync,
            )
        });
        let tooltip = hover.and_then(|(_, at)| self.tooltip(at, hover_values, annotation, cx));
        let steps = self.steps.clone();
        let bands = self.bands.clone();
        let marks = self.marks.clone();
        let status_colors = status::Colors::new(cx);
        let legend = self.stored.as_ref().map(|stored| {
            status::legend(
                &self.bands,
                &self.marks,
                (start, end),
                &stored.status,
                stored.truncated,
                status_colors,
                muted,
            )
        });
        let empty = if !has_data && self.stored.is_some() {
            Some("此主机没有可用历史数据")
        } else if !has_data {
            Some("等待采样数据")
        } else if !visible.contains(&true) {
            Some("选择指标以显示趋势")
        } else {
            None
        };

        v_flex()
            .size_full()
            .pt_2()
            .gap_1p5()
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(
                        div()
                            .relative()
                            .w(px(AXIS_GUTTER))
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(muted)
                            .children(axis_marks.iter().map(|&(value, at, alpha)| {
                                div()
                                    .absolute()
                                    .right(px(9.))
                                    .top(relative(at.max(0.)))
                                    .mt(px(-7.))
                                    .line_height(px(14.))
                                    .text_color(muted.opacity(alpha))
                                    .child(format!("{value}%"))
                            })),
                    )
                    .child(
                        div()
                            .id("trend-plot")
                            .relative()
                            .min_w_0()
                            .flex_1()
                            .when(empty.is_none(), |plot| plot.cursor_crosshair())
                            .on_scroll(cx.listener(Self::on_scroll))
                            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                this.hover_at(event.position.x, event.position.y, cx)
                            }))
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if !*hovered {
                                    this.clear_hover(cx);
                                }
                            }))
                            .on_mouse_exit({
                                let plot = cx.entity().downgrade();
                                move |_: &MouseExitEvent, _, cx| {
                                    if let Some(plot) = plot.upgrade() {
                                        plot.update(cx, |this, cx| this.clear_hover(cx));
                                    }
                                }
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    if this.interactive() {
                                        this.view.hold();
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                    if this.interactive() && !this.view.following() {
                                        this.view.go_latest(SLOW);
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(
                                canvas(
                                    move |bounds, window, _| {
                                        let previous = chart_bounds.replace(Some(bounds));
                                        if previous.is_none_or(|previous| {
                                            previous.size.width != bounds.size.width
                                        }) {
                                            window.request_animation_frame();
                                        }
                                    },
                                    move |bounds, _, window, _| {
                                        if hover.is_some() {
                                            let chart = chart.clone();
                                            window.on_mouse_event(
                                                move |event: &MouseMoveEvent, phase, _, cx| {
                                                    if phase == DispatchPhase::Capture
                                                        && !bounds.contains(&event.position)
                                                    {
                                                        let _ = chart.update(cx, Self::clear_hover);
                                                    }
                                                },
                                            );
                                        }
                                        if bounds.size.width <= px(1.)
                                            || bounds.size.height <= px(1.)
                                        {
                                            return;
                                        }
                                        window.with_content_mask(
                                            Some(ContentMask { bounds }),
                                            |window| {
                                                status::paint_bands(
                                                    &bands,
                                                    (start, end),
                                                    bounds,
                                                    status_colors,
                                                    window,
                                                );
                                                // 轴对齐网格无需逐线生成描边路径。
                                                for &(_, at, alpha) in &axis_marks {
                                                    let y = bounds.top()
                                                        + (bounds.size.height - px(1.))
                                                            * at.clamp(0., 1.);
                                                    window.paint_quad(fill(
                                                        Bounds::new(
                                                            point(bounds.left(), y),
                                                            size(bounds.size.width, px(1.)),
                                                        ),
                                                        grid.opacity(alpha),
                                                    ));
                                                }
                                                for (at, _) in tick_lines.iter() {
                                                    let x = bounds.left()
                                                        + bounds.size.width * fraction_at(*at);
                                                    window.paint_quad(fill(
                                                        Bounds::new(
                                                            point(x, bounds.top()),
                                                            size(px(1.), bounds.size.height),
                                                        ),
                                                        grid,
                                                    ));
                                                }
                                                for (index, runs) in steps.iter().enumerate() {
                                                    if visible[index] {
                                                        paint_steps(
                                                            runs,
                                                            (start, end),
                                                            bounds,
                                                            colors[index],
                                                            false,
                                                            axis_top,
                                                            window,
                                                        );
                                                    }
                                                }
                                                status::paint_marks(
                                                    &marks,
                                                    (start, end),
                                                    bounds,
                                                    status_colors,
                                                    window,
                                                );
                                                if let Some((fraction, _)) = hover {
                                                    let x = bounds.left()
                                                        + bounds.size.width * fraction;
                                                    let mut line = PathBuilder::stroke(px(1.))
                                                        .dash_array(&[px(3.), px(3.)]);
                                                    line.move_to(point(x, bounds.top()));
                                                    line.line_to(point(x, bounds.bottom()));
                                                    if let Ok(path) = line.build() {
                                                        window.paint_path(path, crosshair);
                                                    }
                                                    for (index, value) in
                                                        hover_values.into_iter().enumerate()
                                                    {
                                                        if let Some(value) = value {
                                                            let y = value_y(
                                                                bounds,
                                                                value.value / axis_top,
                                                            );
                                                            window.paint_quad(quad(
                                                                Bounds::new(
                                                                    point(x - px(4.), y - px(4.)),
                                                                    size(px(8.), px(8.)),
                                                                ),
                                                                px(4.),
                                                                colors[index],
                                                                px(1.5),
                                                                marker_edge,
                                                                BorderStyle::Solid,
                                                            ));
                                                        }
                                                    }
                                                }
                                            },
                                        );
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .children(empty.map(|text| {
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(text)
                            }))
                            .children(tooltip),
                    ),
            )
            .child(
                h_flex()
                    .h(px(20.))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(div().w(px(AXIS_GUTTER)).flex_shrink_0())
                    .child(
                        div().relative().flex_1().min_w_0().h_full().children(
                            ticks
                                .iter()
                                .map(|(at, label)| (fraction_at(*at), label))
                                .filter(|(fraction, _)| {
                                    (label_inset..=1. - label_inset).contains(fraction)
                                })
                                .map(|(fraction, label)| {
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left(relative(fraction))
                                        .ml(px(-45.))
                                        .w(px(90.))
                                        .text_center()
                                        .line_height(px(17.))
                                        .child(label.clone())
                                }),
                        ),
                    ),
            )
            .children(legend)
            .child(self.navigator(cx))
            .children(self.drag.is_some().then(|| self.navigator_drag_capture(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{LivePoint, TimeRange, VecDeque, aligned_range, live_segments, visible_live_count};

    #[test]
    fn live_count_handles_wraparound_equal_times_and_clock_rollback() {
        let mut live = VecDeque::with_capacity(8);
        let point = |at, epoch| LivePoint {
            at,
            epoch,
            rollback: false,
            identity: common::SampleIdentity {
                session_id: [1; 16],
                sample_seq: at as u64,
            },
            period: 1000,
            values: [None; 3],
        };
        assert_eq!(visible_live_count(&live, (0, 10).into()), 0);
        live.extend((0..8).map(|at| point(at, 0)));
        live.drain(..5);
        live.extend([
            point(8, 0),
            point(3, 1),
            point(5, 1),
            point(5, 1),
            point(2, 2),
        ]);
        assert!(!live.as_slices().1.is_empty());
        assert_eq!(live_segments(&live).count(), 4);
        for from in 0..10 {
            for to in from..=10 {
                let range: TimeRange = (from, to).into();
                let expected = live.iter().filter(|p| from <= p.at && p.at < to).count();
                assert_eq!(visible_live_count(&live, range), expected);
            }
        }
    }

    #[test]
    fn history_query_covers_full_utc_buckets_and_carry_in_margin() {
        let range = aligned_range(-1_050.25, 18_300.75, 5_000);
        assert_eq!(range, (-10_000, 25_000).into());
        assert_eq!(range.from.rem_euclid(5_000), 0);
        assert_eq!(range.to.rem_euclid(5_000), 0);
    }
}
