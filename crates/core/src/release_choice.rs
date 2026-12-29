//! Compare only the release strategies admitted by preflight.
use crate::{Preflight, Refusal, RefusalKind, ReleaseRecommendation, ReleaseStrategy};
use arcsafe_formats::Format;

struct Candidate {
    // Preflight includes the journal, keep-free reserve and margin in this total.
    peak_required: Option<u64>,
    refused: bool,
    time_rank: Option<usize>,
}

impl Candidate {
    fn from_plan(plan: &Preflight, time_rank: Option<usize>) -> Self {
        Self {
            peak_required: plan.peak_extra_bytes,
            refused: plan.refusal.is_some(),
            time_rank,
        }
    }

    fn fits(&self, available: u64) -> bool {
        !self.refused && self.peak_required.is_some_and(|peak| peak <= available)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RankedBy {
    Time,
    Space,
    OnlyFit,
}

fn rank(candidates: &[Candidate], available: u64) -> Option<(usize, RankedBy)> {
    let fitting = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.fits(available));
    let (_, first) = fitting.clone().next()?;
    let use_time = fitting
        .clone()
        .all(|(_, candidate)| candidate.time_rank.is_some())
        && fitting
            .clone()
            .any(|(_, candidate)| candidate.time_rank != first.time_rank);
    let reason = if fitting.clone().nth(1).is_none() {
        RankedBy::OnlyFit
    } else if use_time {
        RankedBy::Time
    } else {
        RankedBy::Space
    };
    fitting
        .min_by_key(|(_, candidate)| {
            (
                candidate.time_rank.filter(|_| use_time),
                candidate.peak_required,
            )
        })
        .map(|(index, _)| (index, reason))
}

pub(crate) fn speed_preference_available(eof: &Preflight, sparse: &Preflight) -> bool {
    let available = sparse.free_bytes;
    Candidate::from_plan(eof, None).fits(available)
        && Candidate::from_plan(sparse, None).fits(available)
        && zip_speed_preference(eof, sparse).is_some()
}

fn zip_speed_preference(eof: &Preflight, sparse: &Preflight) -> Option<ReleaseRecommendation> {
    use crate::streaming::MIB;

    // P03 and P07 measured the serial, single-member ZIP path on NTFS. An
    // explicit keep-free floor adds path-based checks to each EOF write.
    // Streaming groups its writes and uses the open file's volume for those
    // checks. Without that cost, EOF avoids an extra pass and interior syncs.
    let [entry] = eof.inspection.entries.as_slice() else {
        return None;
    };
    let [streamed_entry] = sparse.inspection.entries.as_slice() else {
        return None;
    };
    if eof.inspection.format != Format::Zip
        || eof.inspection.encrypted != Some(false)
        || eof.inspection.split
        || eof.budget?.strategy != ReleaseStrategy::ReverseTruncation
        || sparse.budget?.strategy != ReleaseStrategy::MemberStreaming
        || eof.options.verify_first
        || entry != streamed_entry
        || entry.directory
        || !(32 * MIB..=128 * MIB).contains(&entry.size)
        || sparse.stream_chunks.get(&0)?.len() < 2
    {
        return None;
    }
    let extent = entry.extent.as_ref()?;
    matches!(extent.method, 0 | 8).then_some(if eof.options.extra_reserve_bytes > 0 {
        ReleaseRecommendation::FewerSpaceChecks
    } else {
        ReleaseRecommendation::LessCheckpointWork
    })
}

pub(crate) fn prefer_speed(
    eof: Preflight,
    sparse: Option<Preflight>,
    legacy_sparse_selected: bool,
) -> Preflight {
    use ReleaseRecommendation::*;

    let preference = sparse
        .as_ref()
        .and_then(|plan| zip_speed_preference(&eof, plan));
    let prefer_sparse = preference == Some(FewerSpaceChecks);
    let available = sparse
        .as_ref()
        .map_or(eof.free_bytes, |plan| plan.free_bytes);
    let mut candidates = vec![Candidate::from_plan(
        &eof,
        preference.map(|_| usize::from(prefer_sparse)),
    )];
    if let Some(plan) = &sparse {
        candidates.push(Candidate::from_plan(
            plan,
            preference.map(|_| usize::from(!prefer_sparse)),
        ));
    }
    let (index, reason) = match rank(&candidates, available) {
        Some((index, RankedBy::Time)) => (index, preference.expect("Time ranking had evidence")),
        Some((index, RankedBy::Space)) => (index, LeastSpaceFallback),
        Some((index, RankedBy::OnlyFit)) => (index, OnlyFittingPlan),
        None => (usize::from(legacy_sparse_selected), NoFittingPlan),
    };
    let mut report = if index == 1 {
        sparse.expect("Selected sparse plan was evaluated")
    } else {
        eof
    };
    if report.refusal.is_none()
        && let Some(required) = report.peak_extra_bytes
    {
        report.free_bytes = available;
        if let Some(simulation) = &mut report.simulation {
            simulation.update_available(available, required);
        }
        if available < required {
            let refusal = Refusal::new(
                RefusalKind::OutputSpace {
                    available,
                    required,
                },
                format!(
                    "Insufficient free space: {available} bytes available, {required} estimated required"
                ),
            );
            report.refusal_kind = Some(refusal.kind);
            report.refusal = Some(refusal.to_string());
        }
    }
    if reason == NoFittingPlan {
        // There is no selected strategy to wait for. A new review can choose
        // one after space is freed. After selection, normal wait/retry applies.
        report.options.wait_for_space = false;
    }
    report.release_recommendation = Some(reason);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use RankedBy::*;

    #[test]
    fn selects_less_work_within_the_total_space_budget() {
        let gib = 1024 * 1024 * 1024;
        let peaks = [5 * gib, 7 * gib / 2, 12 * gib / 5];
        let plans = std::array::from_fn::<_, 3, _>(|index| Candidate {
            peak_required: Some(peaks[index]),
            refused: false,
            time_rank: Some(index),
        });
        for (available, expected) in [
            (6 * gib, Some((0, Time))),
            (4 * gib, Some((1, Time))),
            (3 * gib, Some((2, OnlyFit))),
            (2 * gib, None),
            (peaks[0], Some((0, Time))),
            (peaks[1], Some((1, Time))),
            (peaks[2], Some((2, OnlyFit))),
            (peaks[2] - 1, None),
        ] {
            assert_eq!(rank(&plans, available), expected);
        }
    }

    #[test]
    fn excludes_refusals_and_falls_back_when_comparison_lacks_evidence() {
        let mut plans = [
            Candidate {
                peak_required: Some(1),
                refused: true,
                time_rank: Some(0),
            },
            Candidate {
                peak_required: None,
                refused: false,
                time_rank: Some(0),
            },
            Candidate {
                peak_required: Some(5),
                refused: false,
                time_rank: Some(0),
            },
            Candidate {
                peak_required: Some(3),
                refused: false,
                time_rank: None,
            },
        ];
        assert_eq!(rank(&plans, 5), Some((3, Space)));
        plans[3].time_rank = Some(0);
        assert_eq!(rank(&plans, 5), Some((3, Space)));
        assert_eq!(rank(&plans, 2), None);
    }
}
