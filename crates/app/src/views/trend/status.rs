//! 缺口、同步和保留边界与阶梯共用同一组裁切后的证据。

use client::history::SyncStatus;
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::*;
use history::GapReason;

use super::{
    playback::{Band, BandKind, Mark},
    viewport::date_time,
};

#[derive(Clone, Copy)]
pub(super) struct Colors {
    gap: Hsla,
    sync: Hsla,
    expired: Hsla,
    mark: Hsla,
}

impl Colors {
    pub(super) fn new(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            gap: theme.chart_3,
            sync: theme.muted_foreground,
            expired: theme.muted_foreground,
            mark: theme.chart_2,
        }
    }
}

pub(super) fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms} 毫秒"),
        1_000..=59_999 if !ms.is_multiple_of(1_000) => format!("{:.3} 秒", ms as f64 / 1_000.),
        1_000..=59_999 => format!("{} 秒", ms / 1_000),
        60_000..=3_599_999 => format!("{} 分 {} 秒", ms / 60_000, ms / 1_000 % 60),
        3_600_000..=86_399_999 => format!("{} 小时 {} 分", ms / 3_600_000, ms / 60_000 % 60),
        _ => format!("{} 天 {} 小时", ms / 86_400_000, ms / 3_600_000 % 24),
    }
}

fn reason(reason: GapReason) -> &'static str {
    match reason {
        GapReason::Disabled => "停止记录",
        GapReason::Storage => "存储故障",
        GapReason::RecorderOverrun => "记录队列丢样",
        GapReason::Rebooted => "主机重启",
        GapReason::Stopped => "服务正常停止",
        GapReason::Interrupted => "服务中断",
        GapReason::Sleep => "主机休眠",
        GapReason::ClockJump => "时钟跳变",
        GapReason::Stalled => "采样停顿",
        GapReason::Unknown => "原因未知",
    }
}

fn sync_label(status: Option<&SyncStatus>) -> &'static str {
    match status {
        Some(SyncStatus::Offline) => "本地无缓存",
        Some(SyncStatus::Failed { .. }) => "同步失败",
        Some(SyncStatus::InProgress) => "正在同步",
        _ => "尚未同步",
    }
}

pub(super) fn annotation(
    bands: &[Band],
    marks: &[Mark],
    at: f64,
    tolerance: f64,
    status: Option<&SyncStatus>,
) -> Option<String> {
    let i = marks.partition_point(|mark| (mark.at as f64) < at);
    let mark = [marks.get(i), i.checked_sub(1).and_then(|i| marks.get(i))]
        .into_iter()
        .flatten()
        .filter(|mark| (mark.at as f64 - at).abs() <= tolerance)
        .min_by(|a, b| {
            (a.at as f64 - at)
                .abs()
                .total_cmp(&(b.at as f64 - at).abs())
        });
    if let Some(mark) = mark {
        let name = if mark.rollback {
            "时钟回拨"
        } else {
            "时钟分段"
        };
        return Some(format!("{name} · {}", date_time(mark.at as f64, true)));
    }
    let index = bands.partition_point(|band| (band.range.to as f64) <= at);
    let band = bands
        .get(index)
        .filter(|band| band.range.from as f64 <= at)?;
    Some(match band.kind {
        BandKind::Gap {
            reason: why,
            duration: ms,
        } => format!("记录空缺 · {} · {}", reason(why), duration(ms)),
        BandKind::Expired { until: Some(until) } => {
            format!("已过保留范围 · {} 之前", date_time(until as f64, false))
        }
        BandKind::Expired { until: None } => "服务器已淘汰；此处无本地记录".into(),
        BandKind::Sync => sync_label(status).into(),
    })
}

fn visible_bands(bands: &[Band], start: f64, end: f64) -> &[Band] {
    let first = bands.partition_point(|band| band.range.to as f64 <= start);
    let remaining = &bands[first..];
    &remaining[..remaining.partition_point(|band| band.range.from as f64 <= end)]
}

fn visible_marks(marks: &[Mark], start: f64, end: f64) -> &[Mark] {
    let first = marks.partition_point(|mark| (mark.at as f64) < start);
    let remaining = &marks[first..];
    &remaining[..remaining.partition_point(|mark| mark.at as f64 <= end)]
}

pub(super) fn legend(
    bands: &[Band],
    marks: &[Mark],
    (start, end): (f64, f64),
    status: &SyncStatus,
    truncated: bool,
    colors: Colors,
    muted: Hsla,
) -> AnyElement {
    let mut present = [false; 3];
    for band in visible_bands(bands, start, end) {
        present[match band.kind {
            BandKind::Gap { .. } => 0,
            BandKind::Sync => 1,
            BandKind::Expired { .. } => 2,
        }] = true;
    }
    let visible_mark = !visible_marks(marks, start, end).is_empty();
    let label = |word, symbol, color| {
        h_flex()
            .gap_1()
            .child(div().text_color(color).child(symbol))
            .child(word)
    };
    h_flex()
        .pl(px(46.))
        .gap_3()
        .flex_shrink_0()
        .text_size(px(11.))
        .text_color(muted)
        .children(present[0].then(|| label("记录空缺", "╱╱", colors.gap)))
        .children(
            (present[1] || matches!(status, SyncStatus::Failed { .. }))
                .then(|| label(sync_label(Some(status)), "▦", colors.sync)),
        )
        .children(present[2].then(|| label("已过保留范围", "▬", colors.expired)))
        .children(visible_mark.then(|| label("时钟变化", "┆", colors.mark)))
        .children(truncated.then(|| label("查询结果受限 · 请放大", "◌", colors.sync)))
        .into_any_element()
}

pub(super) fn paint_bands(
    bands: &[Band],
    (start, end): (f64, f64),
    bounds: Bounds<Pixels>,
    colors: Colors,
    window: &mut Window,
) {
    let span = (end - start).max(1.);
    let width = f32::from(bounds.size.width);
    let scale = window.scale_factor();
    for band in visible_bands(bands, start, end) {
        let left = (((band.range.from as f64 - start) / span) as f32 * width).max(0.);
        let right = (((band.range.to as f64 - start) / span) as f32 * width).min(width);
        if left >= right {
            continue;
        }
        let pos = |x, y| point(bounds.left() + px(x), bounds.top() + px(y));
        let rect = Bounds::new(pos(left, 0.), size(px(right - left), bounds.size.height));
        match band.kind {
            BandKind::Gap { .. } | BandKind::Sync => {
                // 两种底纹的周期都是 8 个逻辑像素，锚定画布而非随采样移动的左边界。
                // 仅向左补足到一整个周期并裁切，避免为每个点或斜线构建独立路径。
                let origin = left - left.rem_euclid(8.);
                let tile = Bounds::new(
                    pos(origin, 0.),
                    size(px(right - origin), bounds.size.height),
                );
                let (base, pattern) = if band.kind == BandKind::Sync {
                    (
                        colors.sync.opacity(0.05),
                        checkerboard(colors.sync.opacity(0.06), 4. * scale),
                    )
                } else {
                    (
                        colors.gap.opacity(0.09),
                        pattern_slash(colors.gap.opacity(0.36), scale, 7. * scale),
                    )
                };
                window.paint_quad(fill(rect, base));
                window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
                    window.paint_quad(fill(tile, pattern));
                });
            }
            BandKind::Expired { .. } => {
                window.paint_quad(fill(rect, colors.expired.opacity(0.15)));
                if band.range.to as f64 <= end {
                    window.paint_quad(fill(
                        Bounds::new(pos(right - 1., 0.), size(px(1.), bounds.size.height)),
                        colors.expired.opacity(0.5),
                    ));
                }
            }
        }
    }
}

pub(super) fn paint_marks(
    marks: &[Mark],
    (start, end): (f64, f64),
    bounds: Bounds<Pixels>,
    colors: Colors,
    window: &mut Window,
) {
    let marks = visible_marks(marks, start, end);
    if marks.is_empty() {
        return;
    }
    let mut lines = PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(2.)]);
    for mark in marks {
        let x = bounds.left()
            + bounds.size.width * ((mark.at as f64 - start) / (end - start).max(1.)) as f32;
        lines.move_to(point(x, bounds.top()));
        lines.line_to(point(x, bounds.bottom()));
    }
    if let Ok(path) = lines.build() {
        window.paint_path(path, colors.mark.opacity(0.8));
    }
}

#[cfg(test)]
mod tests {
    use super::{Band, BandKind, Mark, visible_bands, visible_marks};

    #[test]
    fn bands_have_exclusive_ends_and_marks_include_both_window_edges() {
        let bands = [0, 10, 20, 30].map(|at| Band {
            range: (at, at + 10).into(),
            kind: BandKind::Sync,
        });
        let marks = [0, 10, 20, 30].map(|at| Mark {
            at,
            rollback: false,
        });
        assert_eq!(visible_bands(&bands, 10., 20.), &bands[1..3]);
        assert_eq!(visible_marks(&marks, 10., 20.), &marks[1..3]);
        assert_eq!(visible_bands(&bands, 10.5, 19.5), &bands[1..2]);
        assert!(visible_marks(&marks, 10.5, 19.5).is_empty());
        assert!(visible_bands(&bands, 40., 50.).is_empty());
    }
}
