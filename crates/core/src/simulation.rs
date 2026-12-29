#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpacePhase {
    Start,
    Journal,
    Write,
    Release,
    Finish,
}

impl SpacePhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Before extraction",
            Self::Journal => "Journal budget",
            Self::Write => "After writing output",
            Self::Release => "After source release",
            Self::Finish => "After extraction",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpacePoint {
    pub step: usize,
    pub phase: SpacePhase,
    /// Negative projections indicate that the modeled writes exceed free space.
    pub free_bytes: i128,
}

#[derive(Clone, Debug)]
pub struct SpaceSimulation {
    pub start_free_bytes: u64,
    pub lowest_free_bytes: i128,
    pub finish_free_bytes: i128,
    /// The planning floor, including both keep-free and the output margin.
    pub floor_bytes: u64,
    pub shortfall_bytes: u64,
    /// Ordered extrema of the model. Large jobs may omit intermediate steps.
    pub points: Vec<SpacePoint>,
}

impl SpaceSimulation {
    pub(crate) fn update_available(&mut self, available: u64, peak_required: u64) {
        let delta = i128::from(available) - i128::from(self.start_free_bytes);
        self.start_free_bytes = available;
        self.lowest_free_bytes += delta;
        self.finish_free_bytes += delta;
        self.shortfall_bytes = peak_required.saturating_sub(available);
        for point in &mut self.points {
            point.free_bytes += delta;
        }
    }
}

pub(crate) struct Trace {
    initial: u64,
    floor: u64,
    stride: usize,
    step: usize,
    last: i128,
    low: i128,
    extremes: Option<(SpacePoint, SpacePoint)>,
    points: Vec<SpacePoint>,
}

impl Trace {
    pub(crate) fn new(initial: u64, floor: u64, write_steps: usize) -> Self {
        let start = SpacePoint {
            step: 0,
            phase: SpacePhase::Start,
            free_bytes: initial.into(),
        };
        Self {
            initial,
            floor,
            // At most two points for each of 48 buckets, plus endpoints.
            stride: write_steps.saturating_mul(2).saturating_add(1).div_ceil(48),
            step: 0,
            last: start.free_bytes,
            low: start.free_bytes,
            extremes: None,
            points: vec![start],
        }
    }

    pub(crate) fn record(&mut self, phase: SpacePhase, required: impl Into<i128>) {
        self.step += 1;
        self.last = i128::from(self.initial) + i128::from(self.floor) - required.into();
        self.low = self.low.min(self.last);
        let point = SpacePoint {
            step: self.step,
            phase,
            free_bytes: self.last,
        };
        let (low, high) = self.extremes.get_or_insert((point, point));
        if point.free_bytes < low.free_bytes {
            *low = point;
        }
        if point.free_bytes >= high.free_bytes {
            *high = point;
        }
        if self.step.is_multiple_of(self.stride) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if let Some((low, high)) = self.extremes.take() {
            if low.step != high.step {
                self.points
                    .push(if low.step < high.step { low } else { high });
            }
            self.points
                .push(if low.step > high.step { low } else { high });
        }
    }

    pub(crate) fn finish(mut self, peak_required: u64) -> SpaceSimulation {
        self.flush();
        self.points.push(SpacePoint {
            step: self.step + 1,
            phase: SpacePhase::Finish,
            free_bytes: self.last,
        });
        SpaceSimulation {
            start_free_bytes: self.initial,
            lowest_free_bytes: self.low,
            finish_free_bytes: self.last,
            floor_bytes: self.floor,
            shortfall_bytes: peak_required.saturating_sub(self.initial),
            points: self.points,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_keeps_extrema_in_order_and_preserves_signed_shortfall() {
        let mut trace = Trace::new(100, 10, 1000);
        trace.record(SpacePhase::Journal, 15_u64);
        for n in 0..1000 {
            trace.record(SpacePhase::Write, if n == 14 { 150_u64 } else { 90 });
            trace.record(SpacePhase::Release, if n == 21 { -20_i128 } else { 40 });
        }
        let report = trace.finish(150);
        assert!(report.points.len() <= 98);
        assert!(
            report
                .points
                .windows(2)
                .all(|pair| pair[0].step < pair[1].step)
        );
        assert!(report.points.iter().any(|point| point.free_bytes == 130));
        assert!(report.points.iter().any(|point| point.free_bytes == -40));
        assert_eq!(report.lowest_free_bytes, -40);
        assert_eq!(report.finish_free_bytes, 70);
        assert_eq!(report.shortfall_bytes, 50);
    }
}
