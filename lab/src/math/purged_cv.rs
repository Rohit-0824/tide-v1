//! Purged / embargoed cross-validation folds (V6-18 / KILO-12).
//!
//! Pure `std`, zero-dependency research mathematics. No OMS, ledger, broker,
//! network, filesystem, or clock access. Floating-point research metrics must
//! never enter authoritative integer-paise financial state.
//!
//! All interval arithmetic uses checked i64 operations to avoid overflow
//! on extreme `start_ms` / `end_ms` / `purge_ms` / `embargo_ms` values.

use crate::math::MathError;

/// A single inclusive observation interval with a label availability timestamp.
/// Purging extends its end through `max(end_ms, label_available_ms)`.
/// `start_ms <= end_ms` is required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservationInterval {
    pub index: usize,
    pub start_ms: i64,
    pub end_ms: i64,
    pub label_available_ms: i64,
}

impl ObservationInterval {
    pub fn new(index: usize, start_ms: i64, end_ms: i64, label_available_ms: i64) -> Self {
        Self {
            index,
            start_ms,
            end_ms,
            label_available_ms,
        }
    }
}

/// A single purged/embargoed partition fold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartitionFold {
    pub fold_index: usize,
    pub train_indices: Vec<usize>,
    pub test_indices: Vec<usize>,
    pub purged_indices: Vec<usize>,
    pub embargoed_indices: Vec<usize>,
}

/// Stats summary across CPCV folds.
/// NOTE: cannot derive Eq because mean_test_size is f64 (not Eq).
#[derive(Clone, Debug, PartialEq)]
pub struct CpcvFoldStats {
    pub total_folds: usize,
    pub total_test_indices: usize,
    pub min_test_size: usize,
    pub max_test_size: usize,
    pub mean_test_size: f64,
}

/// Summary of fold index ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldRangeSummary {
    pub fold_count: usize,
    pub min_train: usize,
    pub max_train: usize,
    pub min_test: usize,
    pub max_test: usize,
    pub interval_count: usize,
}

/// Build one fold from the selected test positions. Purge any candidate whose
/// effective interval touches a test interval padded by `purge_ms` on both
/// sides. Embargo remaining candidates that start within `embargo_ms` after
/// any test interval's effective end. The remaining candidates form training.
pub fn build_purged_fold(
    intervals: &[ObservationInterval],
    test_group_indices: &[usize],
    purge_ms: i64,
    embargo_ms: i64,
) -> Result<PartitionFold, MathError> {
    if intervals.is_empty() {
        return Err(MathError::EmptyInput);
    }
    if purge_ms < 0 {
        return Err(MathError::InvalidParameter { name: "purge_ms" });
    }
    if embargo_ms < 0 {
        return Err(MathError::InvalidParameter { name: "embargo_ms" });
    }
    if test_group_indices.is_empty() {
        return Err(MathError::InvalidParameter { name: "test_group_indices" });
    }
    let mut test_set: std::collections::HashSet<usize> =
        std::collections::HashSet::with_capacity(test_group_indices.len());
    let mut unique_test_indices = Vec::with_capacity(test_group_indices.len());
    for &gi in test_group_indices {
        if gi >= intervals.len() {
            return Err(MathError::InvalidWindow {
                window: gi,
                series_len: intervals.len(),
            });
        }
        if test_set.insert(gi) {
            unique_test_indices.push(gi);
        }
    }

    let mut test_bounds = Vec::with_capacity(unique_test_indices.len());
    for gi in unique_test_indices {
        let test = &intervals[gi];
        let test_end = test.end_ms.max(test.label_available_ms);
        let purge_start = test
            .start_ms
            .checked_sub(purge_ms)
            .ok_or(MathError::NumericalOverflow)?;
        let purge_end = test_end
            .checked_add(purge_ms)
            .ok_or(MathError::NumericalOverflow)?;
        let embargo_end = test_end
            .checked_add(embargo_ms)
            .ok_or(MathError::NumericalOverflow)?;
        test_bounds.push((purge_start, purge_end, test_end, embargo_end));
    }

    let mut train_indices = Vec::new();
    let mut test_indices = Vec::new();
    let mut purged_indices = Vec::new();
    let mut embargoed_indices = Vec::new();

    for (i, iv) in intervals.iter().enumerate() {
        if test_set.contains(&i) {
            test_indices.push(i);
            continue;
        }
        let iv_end = iv.end_ms.max(iv.label_available_ms);
        let mut is_purged = false;
        let mut is_embargoed = false;
        for &(purge_start, purge_end, test_end, embargo_end) in &test_bounds {
            if iv.start_ms <= purge_end && iv_end >= purge_start {
                is_purged = true;
                break;
            }
            if iv.start_ms > test_end && iv.start_ms <= embargo_end {
                is_embargoed = true;
            }
        }
        if is_purged {
            purged_indices.push(i);
        } else if is_embargoed {
            embargoed_indices.push(i);
        } else {
            train_indices.push(i);
        }
    }

    Ok(PartitionFold {
        fold_index: 0,
        train_indices,
        test_indices,
        purged_indices,
        embargoed_indices,
    })
}

/// Purged K-fold cross-validation: partition sorted intervals into `n_splits`
/// contiguous test groups, build one fold per group.
pub fn purged_k_fold(
    intervals: &[ObservationInterval],
    n_splits: usize,
    purge_ms: i64,
    embargo_ms: i64,
) -> Result<Vec<PartitionFold>, MathError> {
    if intervals.is_empty() {
        return Err(MathError::EmptyInput);
    }
    if n_splits < 2 {
        return Err(MathError::InvalidParameter { name: "n_splits" });
    }
    if n_splits > intervals.len() {
        return Err(MathError::InvalidWindow {
            window: n_splits,
            series_len: intervals.len(),
        });
    }

    let mut folds = Vec::with_capacity(n_splits);
    let group_size = intervals.len() / n_splits;
    let mut remainder = intervals.len() % n_splits;

    let mut start = 0usize;
    for fold_index in 0..n_splits {
        let mut size = group_size;
        if remainder > 0 {
            size += 1;
            remainder -= 1;
        }
        let test_group: Vec<usize> = (start..start + size).collect();
        start += size;
        let mut fold = build_purged_fold(intervals, &test_group, purge_ms, embargo_ms)?;
        fold.fold_index = fold_index;
        folds.push(fold);
    }

    Ok(folds)
}

/// Partition interval indices into `n_groups` contiguous groups.
pub fn partition_groups(
    n: usize,
    n_groups: usize,
) -> Result<Vec<Vec<usize>>, MathError> {
    if n == 0 {
        return Err(MathError::EmptyInput);
    }
    if n_groups < 1 {
        return Err(MathError::InvalidParameter { name: "n_groups" });
    }
    if n_groups > n {
        return Err(MathError::InvalidWindow {
            window: n_groups,
            series_len: n,
        });
    }

    let mut groups = Vec::with_capacity(n_groups);
    let base = n / n_groups;
    let mut remainder = n % n_groups;
    let mut start = 0usize;
    for _ in 0..n_groups {
        let mut size = base;
        if remainder > 0 {
            size += 1;
            remainder -= 1;
        }
        groups.push((start..start + size).collect());
        start += size;
    }
    Ok(groups)
}

/// Generate all combinations of `k` items from `n` (0..n).
pub fn generate_combinations(n: usize, k: usize) -> Result<Vec<Vec<usize>>, MathError> {
    if k == 0 {
        return Ok(vec![Vec::new()]);
    }
    if k > n {
        return Err(MathError::InvalidWindow { window: k, series_len: n });
    }
    let mut out = Vec::new();
    let mut combo: Vec<usize> = (0..k).collect();
    loop {
        out.push(combo.clone());
        // Find rightmost index that can be incremented.
        let mut advanced = false;
        let mut pos = k;
        while pos > 0 {
            pos -= 1;
            if combo[pos] < n - k + pos {
                combo[pos] += 1;
                for j in pos + 1..k {
                    combo[j] = combo[j - 1] + 1;
                }
                advanced = true;
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    Ok(out)
}

/// Combinatorially symmetric cross-validation count: C(n_groups, k_test).
pub fn cpcv_combination_count(n_groups: usize, k_test: usize) -> Result<usize, MathError> {
    if n_groups == 0 {
        return Err(MathError::InvalidParameter { name: "n_groups" });
    }
    if k_test == 0 {
        return Err(MathError::InvalidParameter { name: "k_test" });
    }
    if k_test >= n_groups {
        return Err(MathError::InvalidWindow {
            window: k_test,
            series_len: n_groups,
        });
    }
    // Iterative multiplicative formula to avoid overflow where possible.
    let mut result: u128 = 1;
    for i in 0..k_test {
        result = result
            .checked_mul((n_groups - i) as u128)
            .ok_or(MathError::NumericalOverflow)?
            .checked_div((i + 1) as u128)
            .ok_or(MathError::NumericalOverflow)?;
    }
    result
        .try_into()
        .map_err(|_| MathError::NumericalOverflow)
}

/// Total number of distinct CPCV backtest paths: `phi(N, k) = k * C(N, k) / N`.
pub fn cpcv_path_count(
    n_groups: usize,
    k_test: usize,
) -> Result<usize, MathError> {
    let combos = cpcv_combination_count(n_groups, k_test)? as u128;
    let paths = combos
        .checked_mul(k_test as u128)
        .ok_or(MathError::NumericalOverflow)?
        .checked_div(n_groups as u128)
        .ok_or(MathError::NumericalOverflow)?;
    paths
        .try_into()
        .map_err(|_| MathError::NumericalOverflow)
}

/// Reconstruct the canonical CPCV backtest path matrix mapping
/// `(path_idx, group_idx) -> split_idx`.
///
/// Each of the `k * C(N, k) / N` paths assigns every group `0..n_groups-1`
/// to a unique split index `0..C(N, k)-1` in which that group is held out
/// for test. Matches `agents/qualification.py::reconstruct_cpcv_paths`.
pub fn reconstruct_cpcv_paths(
    n_groups: usize,
    k_test: usize,
    max_combos: usize,
) -> Result<Vec<Vec<usize>>, MathError> {
    if max_combos == 0 {
        return Err(MathError::InvalidParameter { name: "max_combos" });
    }
    let total_combos = cpcv_combination_count(n_groups, k_test)?;
    if total_combos > max_combos {
        return Err(MathError::InvalidWindow {
            window: total_combos,
            series_len: max_combos,
        });
    }
    let n_paths = cpcv_path_count(n_groups, k_test)?;
    let combos = generate_combinations(n_groups, k_test)?;
    let mut per_group_splits: Vec<Vec<usize>> = vec![Vec::with_capacity(n_paths); n_groups];
    for (split_idx, combo) in combos.iter().enumerate() {
        for &group_idx in combo {
            per_group_splits[group_idx].push(split_idx);
        }
    }
    for splits in &per_group_splits {
        if splits.len() != n_paths {
            return Err(MathError::NumericalOverflow);
        }
    }
    let mut paths = Vec::with_capacity(n_paths);
    for path_idx in 0..n_paths {
        let mut path = Vec::with_capacity(n_groups);
        for splits in &per_group_splits {
            path.push(splits[path_idx]);
        }
        paths.push(path);
    }
    Ok(paths)
}

/// Iterate all CPCV folds (test group combinations + purges/embargoes).
pub fn iter_cpcv(
    intervals: &[ObservationInterval],
    n_groups: usize,
    k_test: usize,
    purge_ms: i64,
    embargo_ms: i64,
    max_combos: usize,
) -> Result<Vec<PartitionFold>, MathError> {
    if intervals.is_empty() {
        return Err(MathError::EmptyInput);
    }
    if n_groups == 0 {
        return Err(MathError::InvalidParameter { name: "n_groups" });
    }
    if k_test == 0 {
        return Err(MathError::InvalidParameter { name: "k_test" });
    }
    if k_test >= n_groups {
        return Err(MathError::InvalidWindow {
            window: k_test,
            series_len: n_groups,
        });
    }
    if max_combos == 0 {
        return Err(MathError::InvalidParameter { name: "max_combos" });
    }
    let total_combos = cpcv_combination_count(n_groups, k_test)?;
    if total_combos > max_combos {
        return Err(MathError::InvalidWindow {
            window: total_combos,
            series_len: max_combos,
        });
    }
    let groups = partition_groups(intervals.len(), n_groups)?;
    let combos = generate_combinations(n_groups, k_test)?;

    let mut folds = Vec::with_capacity(combos.len());
    let mut fold_index = 0usize;
    for combo in &combos {
        let test_set: std::collections::HashSet<usize> =
            combo.iter().map(|&g| g).collect();
        let mut test_group_indices = Vec::new();
        for (gi, group) in groups.iter().enumerate() {
            if test_set.contains(&gi) {
                for &idx in group {
                    test_group_indices.push(idx);
                }
            }
        }
        let mut fold = build_purged_fold(intervals, &test_group_indices, purge_ms, embargo_ms)?;
        fold.fold_index = fold_index;
        fold_index += 1;
        folds.push(fold);
    }
    Ok(folds)
}

/// Aggregate stats across CPCV folds.
pub fn cpcv_fold_stats(folds: &[PartitionFold]) -> CpcvFoldStats {
    if folds.is_empty() {
        return CpcvFoldStats {
            total_folds: 0,
            total_test_indices: 0,
            min_test_size: 0,
            max_test_size: 0,
            mean_test_size: 0.0,
        };
    }
    let mut total = 0usize;
    let mut min_test = usize::MAX;
    let mut max_test = 0usize;
    for f in folds {
        let t = f.test_indices.len();
        total += t;
        if t < min_test {
            min_test = t;
        }
        if t > max_test {
            max_test = t;
        }
    }
    CpcvFoldStats {
        total_folds: folds.len(),
        total_test_indices: total,
        min_test_size: min_test,
        max_test_size: max_test,
        mean_test_size: total as f64 / folds.len() as f64,
    }
}

/// Summarize fold index ranges; `interval_count` records the source count.
pub fn fold_range_summary(
    folds: &[PartitionFold],
    interval_count: usize,
) -> FoldRangeSummary {
    if folds.is_empty() {
        return FoldRangeSummary {
            fold_count: 0,
            min_train: 0,
            max_train: 0,
            min_test: 0,
            max_test: 0,
            interval_count,
        };
    }
    let mut min_train = usize::MAX;
    let mut max_train = 0usize;
    let mut min_test = usize::MAX;
    let mut max_test = 0usize;
    for f in folds {
        let tr = f.train_indices.len();
        let te = f.test_indices.len();
        if tr < min_train {
            min_train = tr;
        }
        if tr > max_train {
            max_train = tr;
        }
        if te < min_test {
            min_test = te;
        }
        if te > max_test {
            max_test = te;
        }
    }
    FoldRangeSummary {
        fold_count: folds.len(),
        min_train,
        max_train,
        min_test,
        max_test,
        interval_count,
    }
}

/// Return the interval indices spanned by each fold's [train, test] range.
pub fn folds_partition_intervals(folds: &[PartitionFold]) -> Vec<(usize, usize)> {
    folds
        .iter()
        .map(|f| {
            let lo = f
                .train_indices
                .iter()
                .copied()
                .min()
                .unwrap_or(f.test_indices[0]);
            let hi = f
                .train_indices
                .iter()
                .copied()
                .max()
                .unwrap_or(f.test_indices[0]);
            (lo, hi)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iv(i: usize, start: i64, end: i64, label: i64) -> ObservationInterval {
        ObservationInterval::new(i, start, end, label)
    }

    #[test]
    fn observation_interval_new() {
        let iv = iv(0, 0, 100, 50);
        assert_eq!(iv.index, 0);
        assert_eq!(iv.start_ms, 0);
        assert_eq!(iv.end_ms, 100);
        assert_eq!(iv.label_available_ms, 50);
    }

    #[test]
    fn build_purged_fold_basic() {
        let intervals = vec![
            iv(0, 0, 10, 5),
            iv(1, 11, 20, 15),
            iv(2, 21, 30, 25),
            iv(3, 31, 40, 35),
        ];
        let fold = build_purged_fold(&intervals, &[1], 0, 0).unwrap();
        assert_eq!(fold.test_indices, vec![1]);
        assert_eq!(fold.train_indices, vec![0, 2, 3]);
        assert!(fold.purged_indices.is_empty());
        assert!(fold.embargoed_indices.is_empty());
    }

    #[test]
    fn build_purged_fold_purges_adjacent() {
        let intervals = vec![
            iv(0, 0, 10, 5),
            iv(1, 11, 20, 15),
            iv(2, 21, 30, 25),
        ];
        // purge_ms=5: interval 0 ends at 10, test starts at 11, 11-5=6 <= 10 => purged.
        let fold = build_purged_fold(&intervals, &[1], 5, 0).unwrap();
        assert!(fold.purged_indices.contains(&0));
        assert_eq!(fold.test_indices, vec![1]);
    }

    #[test]
    fn build_purged_fold_embargoes_after() {
        let intervals = vec![
            iv(0, 0, 10, 5),
            iv(1, 11, 20, 15),
            iv(2, 21, 30, 25),
        ];
        // embargo_ms=5: interval 2 starts at 21, test ends at 20, 20+5=25 >= 21 => embargoed.
        let fold = build_purged_fold(&intervals, &[1], 0, 5).unwrap();
        assert!(fold.embargoed_indices.contains(&2));
        assert_eq!(fold.test_indices, vec![1]);
    }

    #[test]
    fn build_purged_fold_empty_intervals() {
        let err = build_purged_fold(&[], &[0], 0, 0).unwrap_err();
        assert!(matches!(err, MathError::EmptyInput));
    }

    #[test]
    fn build_purged_fold_bad_test_index() {
        let intervals = vec![iv(0, 0, 10, 5)];
        let err = build_purged_fold(&intervals, &[5], 0, 0).unwrap_err();
        assert!(matches!(err, MathError::InvalidWindow { .. }));
    }

    #[test]
    fn purged_k_fold_basic() {
        let intervals: Vec<_> = (0..8).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
        let folds = purged_k_fold(&intervals, 4, 0, 0).unwrap();
        assert_eq!(folds.len(), 4);
        // Each interval should appear in exactly one test set across all folds.
        let mut test_seen = std::collections::HashSet::new();
        for f in &folds {
            for &ti in &f.test_indices {
                assert!(test_seen.insert(ti), "test index {ti} repeated");
            }
        }
        assert_eq!(test_seen.len(), 8);
    }

    #[test]
    fn purged_k_fold_too_many_splits() {
        let intervals = vec![iv(0, 0, 10, 5)];
        let err = purged_k_fold(&intervals, 2, 0, 0).unwrap_err();
        assert!(matches!(err, MathError::InvalidWindow { .. }));
    }

    #[test]
    fn partition_groups_basic() {
        let groups = partition_groups(10, 3).unwrap();
        assert_eq!(groups.len(), 3);
        let total: usize = groups.iter().map(|g| g.len()).sum();
        assert_eq!(total, 10);
    }

    #[test]
    fn partition_groups_empty() {
        let err = partition_groups(0, 3).unwrap_err();
        assert!(matches!(err, MathError::EmptyInput));
    }

    #[test]
    fn generate_combinations_basic() {
        let combos = generate_combinations(4, 2).unwrap();
        assert_eq!(combos.len(), 6); // C(4,2) = 6
    }

    #[test]
    fn generate_combinations_k_zero() {
        let combos = generate_combinations(5, 0).unwrap();
        assert_eq!(combos.len(), 1);
        assert!(combos[0].is_empty());
    }

    #[test]
    fn generate_combinations_k_gt_n() {
        let err = generate_combinations(3, 5).unwrap_err();
        assert!(matches!(err, MathError::InvalidWindow { .. }));
    }

    #[test]
    fn cpcv_combination_count_known() {
        assert_eq!(cpcv_combination_count(4, 2).unwrap(), 6);
        assert_eq!(cpcv_combination_count(6, 3).unwrap(), 20);
    }

    #[test]
    fn cpcv_combination_count_k_gt_n() {
        let err = cpcv_combination_count(2, 5).unwrap_err();
        assert!(matches!(err, MathError::InvalidWindow { .. }));
    }

    #[test]
    fn cpcv_path_count_known() {
        assert_eq!(cpcv_path_count(4, 2).unwrap(), 3);
        assert_eq!(cpcv_path_count(6, 2).unwrap(), 5);
        assert_eq!(cpcv_path_count(6, 3).unwrap(), 10);
        assert_eq!(cpcv_path_count(5, 1).unwrap(), 1);
    }

    #[test]
    fn iter_cpcv_basic() {
        let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
        let folds = iter_cpcv(&intervals, 3, 1, 0, 0, 10).unwrap();
        assert_eq!(folds.len(), 3); // C(3,1) = 3
    }

    #[test]
    fn iter_cpcv_exceeds_max_combos() {
        let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
        let err = iter_cpcv(&intervals, 3, 1, 0, 0, 1).unwrap_err();
        assert!(matches!(err, MathError::InvalidWindow { .. }));
    }

    #[test]
    fn cpcv_fold_stats_basic() {
        let folds = vec![
            PartitionFold {
                fold_index: 0,
                train_indices: vec![0, 1],
                test_indices: vec![2],
                purged_indices: vec![],
                embargoed_indices: vec![],
            },
            PartitionFold {
                fold_index: 1,
                train_indices: vec![0],
                test_indices: vec![1, 2],
                purged_indices: vec![],
                embargoed_indices: vec![],
            },
        ];
        let stats = cpcv_fold_stats(&folds);
        assert_eq!(stats.total_folds, 2);
        assert_eq!(stats.total_test_indices, 3);
        assert_eq!(stats.min_test_size, 1);
        assert_eq!(stats.max_test_size, 2);
        assert!((stats.mean_test_size - 1.5).abs() < 1e-9);
    }

    #[test]
    fn cpcv_fold_stats_empty() {
        let stats = cpcv_fold_stats(&[]);
        assert_eq!(stats.total_folds, 0);
        assert_eq!(stats.total_test_indices, 0);
    }

    #[test]
    fn fold_range_summary_uses_interval_count() {
        let folds = vec![
            PartitionFold {
                fold_index: 0,
                train_indices: vec![0, 1],
                test_indices: vec![2],
                purged_indices: vec![],
                embargoed_indices: vec![],
            },
        ];
        let summary = fold_range_summary(&folds, 42);
        assert_eq!(summary.interval_count, 42);
        assert_eq!(summary.fold_count, 1);
        assert_eq!(summary.min_train, 2);
        assert_eq!(summary.max_train, 2);
        assert_eq!(summary.min_test, 1);
        assert_eq!(summary.max_test, 1);
    }

    #[test]
    fn fold_range_summary_empty() {
        let summary = fold_range_summary(&[], 7);
        assert_eq!(summary.fold_count, 0);
        assert_eq!(summary.interval_count, 7);
    }

    #[test]
    fn folds_partition_intervals_basic() {
        let folds = vec![
            PartitionFold {
                fold_index: 0,
                train_indices: vec![0, 2],
                test_indices: vec![1],
                purged_indices: vec![],
                embargoed_indices: vec![],
            },
        ];
        let ranges = folds_partition_intervals(&folds);
        assert_eq!(ranges, vec![(0, 2)]);
    }

    #[test]
    fn checked_arithmetic_no_overflow_on_extremes() {
        // i64::MAX values must not overflow when purge/embargo applied.
        let intervals = vec![
            iv(0, i64::MAX - 100, i64::MAX - 50, 0),
            iv(1, i64::MAX - 40, i64::MAX - 10, 0),
        ];
        // purge_ms = i64::MAX would overflow on unchecked add/sub.
        let err = build_purged_fold(&intervals, &[0], i64::MAX, i64::MAX).unwrap_err();
        assert!(matches!(err, MathError::NumericalOverflow));
    }
}
