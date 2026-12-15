use gpui_kit::*;
use std::cell::{RefCell, RefMut};

/// 折桶周期，以及该桶中当前连续有效片段的覆盖时长。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MeanCoverage {
    pub(super) bucket_ms: u64,
    pub(super) valid_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StepReading {
    pub(super) value: f32,
    /// 原始阶梯的读数没有均值周期。
    pub(super) mean: Option<MeanCoverage>,
}

#[derive(Clone, Copy)]
pub(super) struct PlotPoint {
    pub(super) at: i64,
    pub(super) reading: StepReading,
}

impl PlotPoint {
    pub(super) fn raw(at: i64, value: f32) -> Self {
        Self {
            at,
            reading: StepReading { value, mean: None },
        }
    }
}

/// 无空缺的一段阶梯；有效区间的结束时刻不包含在段内。
pub(super) struct StepRun {
    points: Vec<PlotPoint>,
    end: i64,
}

impl StepRun {
    pub(super) fn new(points: Vec<PlotPoint>, end: i64) -> Self {
        Self { points, end }
    }

    fn ends_before(&self, at: f64) -> bool {
        self.end as f64 <= at
    }

    pub(super) fn peak_in(runs: &[Self], (start, end): (f64, f64)) -> Option<f32> {
        let first = runs.partition_point(|run| run.ends_before(start));
        runs[first..]
            .iter()
            .take_while(|run| run.points[0].at as f64 <= end)
            .flat_map(|run| {
                // 视口起点前的最后一个样本可能仍覆盖视口左侧。
                let first = run
                    .points
                    .partition_point(|point| point.at as f64 <= start)
                    .saturating_sub(1);
                let last = run.points.partition_point(|point| point.at as f64 <= end);
                run.points[first..last]
                    .iter()
                    .map(|point| point.reading.value)
            })
            .reduce(f32::max)
    }

    pub(super) fn reading_at(runs: &[Self], at: f64) -> Option<StepReading> {
        let run = runs.get(runs.partition_point(|run| run.ends_before(at)))?;
        let index = run.points.partition_point(|point| point.at as f64 <= at);
        Some(run.points[index.checked_sub(1)?].reading)
    }
}

pub(super) fn value_y(bounds: Bounds<Pixels>, value: f32) -> Pixels {
    let inset = px(1.).min(bounds.size.height * 0.5);
    bounds.bottom() - inset - (bounds.size.height - inset * 2.) * value
}

/// 输入序列在聚合后只读。随数据一起替换缓存，保留每条曲线最近一次的几何形状。
#[derive(Default)]
pub(super) struct StepSeries {
    runs: Vec<StepRun>,
    cached: RefCell<Option<(Projection, Geometry)>>,
}

impl StepSeries {
    pub(super) fn new(runs: Vec<StepRun>) -> Self {
        Self {
            runs,
            cached: RefCell::default(),
        }
    }

    pub(super) fn peak_in(&self, time: (f64, f64)) -> Option<f32> {
        StepRun::peak_in(&self.runs, time)
    }

    pub(super) fn reading_at(&self, at: f64) -> Option<StepReading> {
        StepRun::reading_at(&self.runs, at)
    }

    fn geometry(&self, projection: Projection) -> RefMut<'_, Geometry> {
        RefMut::map(self.cached.borrow_mut(), |cached| {
            if cached.as_ref().is_some_and(|(key, _)| *key != projection) {
                *cached = None;
            }
            let (_, geometry) =
                cached.get_or_insert_with(|| (projection, build_geometry(&self.runs, projection)));
            geometry
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Projection {
    time: (f64, f64),
    bounds: Bounds<Pixels>,
    overview: bool,
    axis_top: f32,
}

struct Geometry {
    area: Option<Path>,
    line: Option<Path>,
    dots: Vec<Point<Pixels>>,
}

fn build_geometry(runs: &[StepRun], projection: Projection) -> Geometry {
    let Projection {
        time,
        bounds,
        overview,
        axis_top,
    } = projection;
    let (start, end) = time;
    let position = |at: f64, value: f32| {
        point(
            bounds.left() + bounds.size.width * ((at - start) / (end - start).max(1.)) as f32,
            value_y(bounds, value / axis_top),
        )
    };

    let mut line = PathBuilder::stroke(px(if overview { 1. } else { 1.6 }));
    let mut area = PathBuilder::fill();
    let mut dots = Vec::new();
    let first_run = runs.partition_point(|run| run.ends_before(start));
    for run in &runs[first_run..] {
        let points = &run.points;
        if points[0].at as f64 > end {
            break;
        }
        let first = points
            .partition_point(|point| point.at as f64 <= start)
            .saturating_sub(1);
        let last = points.partition_point(|point| point.at as f64 <= end);
        let from = (points[first].at as f64).max(start);
        let to = (run.end as f64).min(end);
        let mut value = points[first].reading.value;
        let initial = position(from, value);
        if from == to {
            dots.push(initial);
            continue;
        }

        line.move_to(initial);
        area.move_to(initial);
        for next in &points[first + 1..last] {
            if next.reading.value != value {
                let corner = position(next.at as f64, value);
                let jump = position(next.at as f64, next.reading.value);
                line.line_to(corner);
                line.line_to(jump);
                area.line_to(corner);
                area.line_to(jump);
                value = next.reading.value;
            }
        }
        let final_point = position(to, value);
        line.line_to(final_point);
        area.line_to(final_point);
        area.line_to(position(to, 0.));
        area.line_to(position(from, 0.));
        area.close();
    }
    Geometry {
        area: area.build().ok(),
        line: line.build().ok(),
        dots,
    }
}

pub(super) fn paint_steps(
    series: &StepSeries,
    time: (f64, f64),
    bounds: Bounds<Pixels>,
    color: Hsla,
    overview: bool,
    axis_top: f32,
    window: &mut Window,
) {
    let projection = Projection {
        time,
        bounds,
        overview,
        axis_top,
    };
    // GPUI Path 在逻辑像素下共享曲线数据，颜色和缩放在绘制时应用。
    let geometry = series.geometry(projection);
    let radius = px(if overview { 1. } else { 2. });
    for &dot in &geometry.dots {
        window.paint_quad(
            fill(
                Bounds::new(dot - point(radius, radius), size(radius * 2., radius * 2.)),
                color,
            )
            .corner_radii(radius),
        );
    }
    if let Some(path) = &geometry.area {
        window.paint_path(
            path.clone(),
            color.opacity(if overview { 0.09 } else { 0.05 }),
        );
    }
    if let Some(path) = &geometry.line {
        window.paint_path(path.clone(), color);
    }
}

#[cfg(test)]
mod tests {
    use super::{PlotPoint, Projection, StepRun, StepSeries};
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn cached_steps_track_window_bounds_and_axis_changes() {
        let series = StepSeries::new(vec![StepRun::new(vec![PlotPoint::raw(50, 0.5)], 51)]);
        let mut view = Projection {
            time: (0., 50.),
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.))),
            axis_top: 1.,
            overview: false,
        };
        assert_eq!(series.geometry(view).dots, [point(px(100.), px(50.))]);
        view.axis_top = 0.5;
        assert_eq!(series.geometry(view).dots[0].y, px(1.));
        view.bounds.size.width = px(200.);
        assert_eq!(series.geometry(view).dots[0].x, px(200.));
        view.time = (51., 100.);
        assert!(series.geometry(view).dots.is_empty());
    }

    #[test]
    fn peak_uses_visible_steps_and_the_left_edge_carry_in() {
        let runs = [
            StepRun::new(vec![PlotPoint::raw(10, 0.9)], 20),
            StepRun::new(vec![PlotPoint::raw(25, 0.2), PlotPoint::raw(40, 0.8)], 50),
        ];
        assert_eq!(StepRun::peak_in(&runs, (20., 24.)), None);
        assert_eq!(StepRun::peak_in(&runs, (30., 39.)), Some(0.2));
        assert_eq!(StepRun::peak_in(&runs, (30., 41.)), Some(0.8));
    }

    #[test]
    fn readouts_change_at_the_sample_and_leave_missing_intervals_empty() {
        let runs = [
            StepRun::new(vec![PlotPoint::raw(10, 0.2), PlotPoint::raw(23, 0.8)], 29),
            StepRun::new(vec![PlotPoint::raw(42, 0.4)], 43),
        ];
        let value = |at| StepRun::reading_at(&runs, at).map(|reading| reading.value);
        assert_eq!(value(9.9), None);
        assert_eq!(value(10.), Some(0.2));
        assert_eq!(value(22.9), Some(0.2));
        assert_eq!(value(23.), Some(0.8));
        assert_eq!(value(28.9), Some(0.8));
        assert_eq!(value(29.), None);
        assert_eq!(value(41.9), None);
        assert_eq!(value(42.), Some(0.4));
        assert_eq!(value(42.1), Some(0.4));
        assert_eq!(value(43.), None);
    }
}
