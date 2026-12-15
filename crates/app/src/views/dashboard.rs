use crate::notifications::Notices;
use crate::preferences::{ClientPreferences, RefreshRate};
use crate::ui::{ConnectionStatus, panel, request_error, trend_title};
use crate::views::history_settings::{HistoryPreferences, HistorySources};
use crate::views::trend::{Overview, OverviewPlan, Playback, SERIES, TrendPlot, series_colors};
use client::history::{HistoryCache, HistoryError, HistoryQuery, HistorySync, SyncStatus};
use common::{Request, Response, SystemInfo, history_api::TimeRange};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::runtime::Handle;

const INTERVAL_FONT_SIZE: f32 = 12.;

fn refresh_intervals() -> impl Iterator<Item = (Option<u64>, &'static str)> {
    RefreshRate::CHOICES
        .into_iter()
        .map(|(rate, label)| (Some(rate.millis()), label))
        .chain([(None, "暂停")])
}

fn covers(band: TimeRange, visible: TimeRange) -> bool {
    band.from <= visible.from && visible.to <= band.to
}

/// 小幅平移沿用已读数据。大幅放大后丢弃宽窗口，重新读取目标范围的完整细节。
fn query_window(previous: Option<TimeRange>, visible: TimeRange) -> TimeRange {
    let pad = (visible.to.saturating_sub(visible.from) / 8).clamp(30_000, 6 * 60 * 60_000);
    let next = TimeRange {
        from: visible.from.saturating_sub(pad),
        to: visible.to.saturating_add(pad),
    };
    previous
        .filter(|&old| {
            covers(old, visible)
                && old.to.abs_diff(old.from) <= next.to.abs_diff(next.from).saturating_mul(2)
        })
        .unwrap_or(next)
}

pub(crate) struct Dashboard {
    metrics: Entity<MetricCards>,
    trend: Entity<TrendPlot>,
    interval: Option<u64>,
    header: Entity<TrendHeader>,
    refresh_failed: bool,
    active: bool,
    history_task: Option<Task<()>>,
    _polling: Task<()>,
}

impl Dashboard {
    pub(crate) fn new(
        runtime: Handle,
        client: Option<client::Client>,
        notices: Notices,
        connection_status: Entity<ConnectionStatus>,
        cx: &mut Context<Self>,
    ) -> Self {
        let interval = Some(ClientPreferences::get(cx).refresh_rate.millis());
        let trend = cx.new(TrendPlot::new);
        trend.update(cx, |plot, cx| plot.set_interval(interval, cx));
        let polling = cx.spawn(async move |this, cx| {
            let Some(client) = client else {
                return;
            };
            while let Ok(interval) =
                this.update(cx, |view, _| view.interval.filter(|_| view.active))
            {
                if let Some(interval_ms) = interval {
                    let client = client.clone();
                    let mut task = AbortWork(runtime.spawn(async move {
                        client
                            .send_request(Request::GetStatus {
                                interval_ms: Some(interval_ms),
                            })
                            .await
                    }));
                    let response = (&mut task.0).await;
                    let status = if matches!(response, Ok(Ok(_))) {
                        ConnectionStatus::Online
                    } else {
                        ConnectionStatus::Offline
                    };
                    let result = match response {
                        Ok(Ok(Response::Status(info))) => Ok(info),
                        Ok(Ok(response)) => Err(request_error(response)),
                        Ok(Err(error)) => Err(error),
                        Err(error) => Err(error.to_string()),
                    };
                    if this
                        .update(cx, |view, cx| {
                            if !view.active {
                                return;
                            }
                            connection_status
                                .update(cx, |connection, cx| connection.set(status, cx));
                            match result {
                                Ok(info) if view.interval.is_some() => view.record(info, cx),
                                Ok(_) => {}
                                Err(error) if view.interval.is_some() && !view.refresh_failed => {
                                    view.refresh_failed = true;
                                    notices.error(format!("无法刷新系统监控：{error}"), cx);
                                }
                                Err(_) => {}
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(interval.unwrap_or(500)))
                    .await;
            }
        });
        Self {
            metrics: cx.new(|_| MetricCards { latest: None }),
            header: cx.new(|_| TrendHeader {
                trend: trend.clone(),
                visible: [true; SERIES.len()],
            }),
            trend,
            interval,
            refresh_failed: false,
            active: true,
            history_task: None,
            _polling: polling,
        }
    }

    fn record(&mut self, info: SystemInfo, cx: &mut Context<Self>) {
        let values = [
            Some(info.cpu_usage),
            usage(info.memory_usage, info.total_memory),
            info.gpu_usage.map(|value| value as f32),
        ];
        self.trend
            .update(cx, |plot, cx| plot.record_live(&info, values, cx));
        self.metrics.update(cx, |cards, cx| {
            if cards.replace_if_new(info) {
                cx.notify();
            }
        });
        self.refresh_failed = false;
    }

    fn set_interval(&mut self, interval: Option<u64>, cx: &mut Context<Self>) {
        if self.interval == interval {
            return;
        }
        if self.interval.is_none() {
            self.refresh_failed = false;
        }
        self.interval = interval;
        self.trend
            .update(cx, |plot, cx| plot.set_interval(interval, cx));
        cx.notify();
    }

    pub(crate) fn apply_refresh_preference(
        &mut self,
        previous: RefreshRate,
        current: RefreshRate,
        cx: &mut Context<Self>,
    ) {
        if self.interval == Some(previous.millis()) {
            self.set_interval(Some(current.millis()), cx);
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        if !active {
            self.clear_chart_hover(cx);
        }
    }

    pub(crate) fn history_sources(
        &mut self,
        runtime: Handle,
        sources: HistorySources,
        preferences: HistoryPreferences,
        clear: bool,
        cx: &mut Context<Self>,
    ) {
        self.history_task = None;
        let HistorySources { sync, offline } = sources;
        let (cache, anchor) = offline.map_or((None, None), |(cache, at)| (Some(cache), at));
        let window = preferences.trend_window;
        let refresh = preferences.cache.refresh_interval;
        let window_ms = window.as_millis().clamp(1, i64::MAX as u128) as i64;
        self.trend.update(cx, |plot, cx| {
            plot.set_history_window(window_ms as u64, cx);
            if clear {
                plot.set_history(HistoryQuery::default(), cx);
            }
        });
        if sync.is_none() && cache.is_none() {
            return;
        }
        let offline = sync.is_none();
        self.history_task = Some(cx.spawn(async move |this, cx| {
            let mut updates = sync.as_ref().map(|sync| sync.subscribe());
            let mut requested_days = None;
            let mut query_band = None;
            let mut query_pending = true;
            let mut online_error = None;
            let mut overview: Option<Arc<Overview>> = None;
            let mut overview_work: Option<(
                OverviewPlan,
                AbortWork<Result<Overview, HistoryError>>,
            )> = None;
            let mut active: Option<AbortWork<Result<HistoryCache, HistoryError>>> = None;
            let mut deadline = Instant::now();
            while let Ok(state) = this.update(cx, |view, cx| {
                view.active.then(|| view.trend.read(cx).history_range())
            }) {
                let Some(viewport) = state else {
                    // 离开监控页后让在途同步收尾，不再发起新的下载或图表查询。
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    continue;
                };
                let fallback = || {
                    let to = anchor.unwrap_or_else(wall_ms).saturating_add(1);
                    TimeRange {
                        from: to.saturating_sub(window_ms),
                        to,
                    }
                };
                let visible = viewport.unwrap_or_else(fallback);
                let band = query_window(query_band, visible);
                if query_band != Some(band) {
                    query_band = Some(band);
                    query_pending = true;
                }
                // 网络按日续传，同一天内拖动或跟随不打断下载。
                let days = HistorySync::visible_days(visible);
                let latest_day = (visible.to - 1).div_euclid(86_400_000);
                if requested_days.is_none_or(|(old, day)| !covers(old, days) || day != latest_day) {
                    active = None;
                    requested_days = Some((days, latest_day));
                    deadline = Instant::now() + Duration::from_millis(150);
                }
                if let Some(receiver) = &mut updates
                    && receiver.has_changed().unwrap_or(false)
                {
                    receiver.borrow_and_update();
                    query_pending = true;
                }
                if overview_work
                    .as_ref()
                    .is_some_and(|(_, work)| work.0.is_finished())
                {
                    let (_, mut work) = overview_work.take().unwrap();
                    if let Ok(Ok(completed)) = (&mut work.0).await {
                        let completed = Arc::new(completed);
                        overview = Some(completed.clone());
                        if this
                            .update(cx, |view, cx| {
                                view.trend
                                    .update(cx, |plot, cx| plot.set_overview(Some(completed), cx));
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                if active.as_ref().is_some_and(|work| work.0.is_finished()) {
                    let mut completed = active.take().expect("已完成的历史同步任务");
                    match (&mut completed.0).await {
                        Ok(Ok(_)) => {
                            online_error = None;
                        }
                        Ok(Err(err)) => {
                            online_error = Some(err.to_string());
                        }
                        Err(err) => {
                            online_error = Some(err.to_string());
                        }
                    }
                    query_pending = true;
                    deadline = Instant::now()
                        + if online_error.is_some() {
                            refresh.min(Duration::from_secs(10))
                        } else {
                            refresh
                        };
                }
                if query_pending {
                    if let Some(cache) = sync
                        .as_ref()
                        .and_then(|sync| sync.active_cache())
                        .or_else(|| cache.clone())
                    {
                        let query_cache = cache.clone();
                        let mut work =
                            AbortWork(runtime.spawn(async move { query_cache.query(band).await }));
                        if let Ok(Ok(mut query)) = (&mut work.0).await {
                            if overview
                                .as_ref()
                                .is_some_and(|old| old.store_id() != cache.store_id())
                            {
                                overview = None;
                                let _ = this.update(cx, |view, cx| {
                                    view.trend
                                        .update(cx, |plot, cx| plot.set_overview(None, cx));
                                });
                            }
                            let next = OverviewPlan::new(cache.store_id(), &query);
                            if overview_work
                                .as_ref()
                                .is_some_and(|(pending, _)| Some(pending) != next.as_ref())
                            {
                                overview_work = None;
                            }
                            match next {
                                Some(plan)
                                    if overview.as_ref().is_none_or(|old| old.plan() != &plan)
                                        && overview_work.is_none() =>
                                {
                                    let previous = overview.clone();
                                    let pending = plan.clone();
                                    overview_work = Some((
                                        plan,
                                        AbortWork(runtime.spawn(async move {
                                            Overview::load(cache, pending, previous).await
                                        })),
                                    ));
                                }
                                Some(_) => {}
                                None => {
                                    overview_work = None;
                                    if overview.take().is_some() {
                                        let _ = this.update(cx, |view, cx| {
                                            view.trend
                                                .update(cx, |plot, cx| plot.set_overview(None, cx));
                                        });
                                    }
                                }
                            }
                            if offline {
                                query.status = SyncStatus::Offline;
                            } else if let Some(reason) = &online_error {
                                query.status = SyncStatus::Failed {
                                    at_ms: wall_ms(),
                                    reason: reason.clone(),
                                };
                            }
                            let mut prepare = AbortWork(
                                runtime.spawn_blocking(move || Playback::new(query, Some(band))),
                            );
                            let Ok(prepared) = (&mut prepare.0).await else {
                                break;
                            };
                            let applied = this.update(cx, |view, cx| {
                                let visible =
                                    view.trend.read(cx).history_range().unwrap_or(visible);
                                if !view.active || query_window(Some(band), visible) != band {
                                    return false;
                                }
                                view.trend
                                    .update(cx, |plot, cx| plot.set_prepared_history(prepared, cx));
                                true
                            });
                            match applied {
                                Ok(true) => query_pending = false,
                                Ok(false) => {}
                                Err(_) => return,
                            }
                        } else {
                            query_pending = false;
                        }
                    } else {
                        query_pending = false;
                    }
                }
                if active.is_none()
                    && Instant::now() >= deadline
                    && let Some(sync) = sync.clone()
                {
                    requested_days = Some((days, latest_day));
                    active = Some(AbortWork(
                        runtime.spawn(async move { sync.refresh(Some(visible)).await }),
                    ));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }
        }));
    }

    pub(crate) fn clear_chart_hover(&mut self, cx: &mut Context<Self>) {
        self.trend.update(cx, TrendPlot::clear_hover);
    }

    pub(crate) fn interval_control(dashboard: &Entity<Self>, cx: &App) -> Div {
        let selected = dashboard.read(cx).interval;
        let label = refresh_intervals()
            .find(|(value, _)| *value == selected)
            .map_or("—", |(_, label)| label);
        // 与趋势图底部的「实时」状态一致：圆点加短标签，暂停时转为弱化色。
        let state_color = if selected.is_some() {
            cx.theme().success
        } else {
            cx.theme().muted_foreground
        };
        let view = dashboard.downgrade();
        let menu = Button::new("interval")
            .xsmall()
            .compact()
            .ghost()
            .h(px(20.))
            .px(px(6.))
            .rounded_full()
            .accessibility_label(format!("刷新间隔 {label}"))
            .child(
                h_flex()
                    .gap_1p5()
                    .text_size(px(INTERVAL_FONT_SIZE))
                    .text_color(state_color)
                    .child(div().size(px(5.)).rounded_full().bg(state_color))
                    .child(label),
            )
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                refresh_intervals().fold(menu, |menu, (value, label)| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(value == selected)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| view.set_interval(value, cx));
                            }),
                    )
                })
            });
        h_flex()
            .flex_shrink_0()
            .gap_1p5()
            .child(
                div()
                    .text_size(px(INTERVAL_FONT_SIZE))
                    .text_color(cx.theme().muted_foreground)
                    .child("刷新间隔"),
            )
            .child(menu)
    }

    fn render_chart(&self, cx: &App) -> Div {
        let chart = if cx.theme().is_dark() {
            v_flex().border_t_1().border_color(cx.theme().border)
        } else {
            panel(cx)
        };
        chart
            .flex_grow_1()
            .flex_shrink_0()
            .gap_3()
            .p_4()
            .child(
                self.header.clone().cached(
                    StyleRefinement::default()
                        .w_full()
                        .h(rems(1.75))
                        .flex_shrink_0(),
                ),
            )
            .child(
                v_flex()
                    .flex_grow_1()
                    .flex_shrink_0()
                    .min_h(px(208.))
                    .child(self.trend.clone()),
            )
    }
}

/// 图例只因交互而变化，绘图时不需要重新构建按钮和监听器。
struct TrendHeader {
    trend: Entity<TrendPlot>,
    visible: [bool; SERIES.len()],
}

impl Render for TrendHeader {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let colors = series_colors(cx);
        h_flex()
            .size_full()
            .justify_between()
            .gap_3()
            .child(trend_title())
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .children(SERIES.iter().enumerate().map(|(index, label)| {
                        let color = colors[index];
                        let active = self.visible[index];
                        let indicator = if active { color } else { muted.opacity(0.6) };
                        Button::new(("series", index))
                            .small()
                            .accessibility_label(*label)
                            .toggled(active)
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(color.opacity(if active { 0.10 } else { 0. }))
                                    .foreground(if active { cx.theme().foreground } else { muted })
                                    .hover(color.opacity(0.18))
                                    .active(color.opacity(0.25)),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(div().w(px(12.)).h(px(3.)).rounded_full().bg(indicator))
                                    .child(*label),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.visible[index] = !view.visible[index];
                                view.trend.update(cx, |plot, cx| {
                                    plot.set_visible(index, view.visible[index], cx)
                                });
                                cx.notify();
                            }))
                    })),
            )
    }
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("dashboard-scroll")
            .size_full()
            .overflow_y_scroll()
            .when(!cx.theme().is_dark(), |view| view.gap_3().p_4())
            // 卡片有独立的通知边界和确定的高度，趋势图动画帧可直接复用其布局和绘制。
            .child(
                self.metrics.clone().cached(
                    StyleRefinement::default()
                        .w_full()
                        .h(rems(9.5))
                        .flex_shrink_0(),
                ),
            )
            .child(self.render_chart(cx))
    }
}

struct MetricCards {
    latest: Option<SystemInfo>,
}

impl MetricCards {
    // 刷新间隔可能短于服务端采样周期，相同的采样无需重绘。
    fn replace_if_new(&mut self, info: SystemInfo) -> bool {
        if self
            .latest
            .as_ref()
            .is_some_and(|last| last.sample_identity == info.sample_identity)
        {
            return false;
        }
        self.latest = Some(info);
        true
    }
}

impl Render for MetricCards {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        static NUMBERS: std::sync::LazyLock<FontFeatures> =
            std::sync::LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
        let info = self.latest.as_ref();
        let divider = cx.theme().border;
        let metrics = if cx.theme().is_dark() {
            h_flex()
        } else {
            panel(cx)
        };
        metrics
            .size_full()
            .flex_row()
            .items_stretch()
            .gap_0()
            .p_0()
            .font_features(NUMBERS.clone())
            .child(cpu_card(info, cx).flex_1())
            .child(
                memory_card(info, cx)
                    .flex_1()
                    .border_l_1()
                    .border_color(divider),
            )
            .child(
                gpu_card(info, cx)
                    .flex_1()
                    .border_l_1()
                    .border_color(divider),
            )
    }
}

struct AbortWork<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortWork<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

fn cpu_card(info: Option<&SystemInfo>, cx: &App) -> Div {
    let model = info
        .map(|info| info.cpu_model.as_str())
        .filter(|name| !name.is_empty());
    metric_card(0, IconName::Cpu, info.map(|info| info.cpu_usage), model, cx)
        .child(metric_row(
            "温度",
            info.and_then(|info| info.cpu_temperature)
                .map(|value| format!("{value:.1} °C")),
            cx,
        ))
        .child(metric_row(
            "封装功率",
            info.and_then(|info| info.cpu_package_power)
                .map(|value| format!("{value:.1} W")),
            cx,
        ))
}

fn memory_card(info: Option<&SystemInfo>, cx: &App) -> Div {
    let percent = info.and_then(|info| usage(info.memory_usage, info.total_memory));
    let used = info.map(|info| gibibytes(info.memory_usage));
    let total = info.map(|info| gibibytes(info.total_memory));
    metric_card(1, IconName::MemoryStick, percent, Some("物理内存"), cx)
        .child(metric_row("已使用", used, cx))
        .child(metric_row("总容量", total, cx))
}

fn gpu_card(info: Option<&SystemInfo>, cx: &App) -> Div {
    let percent = info
        .and_then(|info| info.gpu_usage)
        .map(|usage| usage as f32);
    let memory = info.and_then(|info| {
        Some(format!(
            "{:.1} / {:.1} GiB",
            gib_value(info.gpu_memory_usage?),
            gib_value(info.gpu_total_memory?)
        ))
    });
    let model = info
        .and_then(|info| info.gpu_model.as_deref())
        .filter(|name| !name.is_empty());
    let sensors = info.and_then(|info| match (info.gpu_temperature, info.gpu_power_watts) {
        (Some(t), Some(w)) => Some(format!("{t:.1} °C · {w:.1} W")),
        (Some(t), None) => Some(format!("{t:.1} °C")),
        (None, Some(w)) => Some(format!("{w:.1} W")),
        (None, None) => None,
    });
    metric_card(2, IconName::Monitor, percent, model, cx)
        .child(metric_row("显存", memory, cx))
        .child(metric_row("温度 / 功率", sensors, cx))
}

fn metric_card(
    index: usize,
    icon: IconName,
    percent: Option<f32>,
    subtitle: Option<&str>,
    cx: &App,
) -> Div {
    let color = series_colors(cx)[index];
    let theme = cx.theme();
    let percent = percent.filter(|value| value.is_finite());
    let value = percent.map_or_else(|| SharedString::from("—"), |v| format!("{v:.1}").into());
    v_flex()
        .min_w_0()
        .px_4()
        .py_3()
        .justify_between()
        .child(
            h_flex()
                .gap_2()
                .justify_between()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .font_semibold()
                        .child(
                            h_flex()
                                .justify_center()
                                .size(rems(1.75))
                                .rounded_md()
                                .bg(color.opacity(0.11))
                                .text_color(color)
                                .child(Icon::from(icon).small()),
                        )
                        .child(SERIES[index]),
                )
                .child(
                    h_flex()
                        .items_baseline()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(rems(1.625))
                                .line_height(rems(2.))
                                .font_semibold()
                                .child(value),
                        )
                        .children(percent.map(|_| {
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(theme.muted_foreground)
                                .child("%")
                        })),
                ),
        )
        .child(
            div()
                .h_1()
                .w_full()
                .rounded_full()
                .bg(color.opacity(0.13))
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(color)
                        .w(relative(percent.unwrap_or(0.).clamp(0., 100.) / 100.)),
                ),
        )
        .child(
            div()
                .truncate()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(subtitle.map_or_else(
                    || SharedString::from("设备信息不可用"),
                    |name| name.to_owned().into(),
                )),
        )
}

fn metric_row(label: &'static str, value: Option<String>, cx: &App) -> Div {
    h_flex()
        .justify_between()
        .gap_1()
        .text_xs()
        .child(
            div()
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .text_color(cx.theme().foreground)
                .font_medium()
                .truncate()
                .child(value.map_or_else(|| SharedString::from("—"), Into::into)),
        )
}

fn gib_value(bytes: u64) -> f64 {
    bytes as f64 / (1024. * 1024. * 1024.)
}

fn gibibytes(bytes: u64) -> String {
    format!("{:.1} GiB", gib_value(bytes))
}

fn usage(used: u64, total: u64) -> Option<f32> {
    (total > 0).then(|| used as f32 / total as f32 * 100.)
}

#[cfg(test)]
mod tests {
    use super::{HistorySync, MetricCards, TimeRange, covers, query_window};
    use common::{SampleIdentity, SystemInfo};

    #[test]
    fn sliding_within_a_day_requeries_locally_without_restarting_sync() {
        let first = query_window(None, (600_000, 610_000).into());
        assert_eq!(first, query_window(Some(first), (620_000, 630_000).into()));
        let next = query_window(Some(first), (640_000, 650_000).into());
        assert_ne!(first, next);
        let days = HistorySync::visible_days(first);
        assert!(covers(days, HistorySync::visible_days(next)));
        assert!(!covers(
            days,
            HistorySync::visible_days((86_390_000, 86_410_000).into())
        ));
    }

    #[test]
    fn zoom_in_replaces_a_wide_possibly_truncated_query() {
        let full = query_window(None, (-86_400_000, 86_400_000).into());
        let detail: TimeRange = (120_000, 420_000).into();
        let band = query_window(Some(full), detail);
        assert_eq!(band, query_window(None, detail));
        assert_ne!(full, band);
        assert!(covers(band, detail));
    }

    #[test]
    fn metric_cards_skip_only_identical_samples() {
        let sample = |session, seq| SystemInfo {
            sample_identity: SampleIdentity {
                session_id: [session; 16],
                sample_seq: seq,
            },
            ..SystemInfo::default()
        };
        let mut cards = MetricCards { latest: None };
        assert!(cards.replace_if_new(sample(1, 1)));
        assert!(!cards.replace_if_new(sample(1, 1)));
        assert!(cards.replace_if_new(sample(1, 2)));
        assert!(cards.replace_if_new(sample(2, 2)));
    }
}
