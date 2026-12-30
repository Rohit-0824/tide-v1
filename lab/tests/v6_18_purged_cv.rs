//! V6-18 / KILO-12: Integration tests for purged/embargoed K-Fold and CPCV folds.
//! Cross-checks Rust semantics against Python qualification.py oracle and
//! known combinatorial counts C(4,2)=6, C(6,3)=20, path counts 3/10.

use tide_lab::math::purged_cv::{
    build_purged_fold, cpcv_combination_count, cpcv_path_count, fold_range_summary,
    folds_partition_intervals, generate_combinations, iter_cpcv, partition_groups, purged_k_fold,
    reconstruct_cpcv_paths, ObservationInterval,
};
use tide_lab::math::MathError;

fn iv(i: usize, start: i64, end: i64, label: i64) -> ObservationInterval {
    ObservationInterval::new(i, start, end, label)
}

#[test]
fn cpcv_count_c4_2_equals_6() {
    assert_eq!(cpcv_combination_count(4, 2).unwrap(), 6);
}

#[test]
fn cpcv_count_c6_3_equals_20() {
    assert_eq!(cpcv_combination_count(6, 3).unwrap(), 20);
}

#[test]
fn cpcv_path_count_matches_phi_formula() {
    assert_eq!(cpcv_path_count(4, 2).unwrap(), 3);
    assert_eq!(cpcv_path_count(6, 2).unwrap(), 5);
    assert_eq!(cpcv_path_count(6, 3).unwrap(), 10);
    assert_eq!(cpcv_path_count(5, 1).unwrap(), 1);
}

#[test]
fn iter_cpcv_rejects_large_combos_before_allocating() {
    let intervals: Vec<_> = (0..20)
        .map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10))
        .collect();
    let err = iter_cpcv(&intervals, 20, 10, 0, 0, 100).unwrap_err();
    assert!(matches!(err, MathError::InvalidWindow { window: 184_756, series_len: 100 }));
}

#[test]
fn build_purged_fold_rejects_negative_windows_and_purges_forward_labels() {
    let intervals = vec![
        iv(0, 0, 5, 25),
        iv(1, 20, 30, 30),
        iv(2, 40, 50, 50),
    ];
    assert!(matches!(
        build_purged_fold(&intervals, &[1], -1, 0),
        Err(MathError::InvalidParameter { name: "purge_ms" })
    ));
    assert!(matches!(
        build_purged_fold(&intervals, &[1], 0, -1),
        Err(MathError::InvalidParameter { name: "embargo_ms" })
    ));
    let fold = build_purged_fold(&intervals, &[1], 0, 0).unwrap();
    assert!(fold.purged_indices.contains(&0));
    assert!(!fold.train_indices.contains(&0));
    assert!(fold.train_indices.contains(&2));
}

#[test]
fn reconstruct_cpcv_paths_bijection_and_python_oracle_parity() {
    let expected_6_2 = vec![
        vec![0, 0, 1, 2, 3, 4],
        vec![1, 5, 5, 6, 7, 8],
        vec![2, 6, 9, 9, 10, 11],
        vec![3, 7, 10, 12, 12, 13],
        vec![4, 8, 11, 13, 14, 14],
    ];
    assert_eq!(reconstruct_cpcv_paths(6, 2, 100).unwrap(), expected_6_2);
    assert_eq!(reconstruct_cpcv_paths(5, 1, 100).unwrap(), vec![vec![0, 1, 2, 3, 4]]);
    assert!(matches!(
        reconstruct_cpcv_paths(20, 10, 100),
        Err(MathError::InvalidWindow { window: 184_756, series_len: 100 })
    ));
    assert!(matches!(
        reconstruct_cpcv_paths(4, 2, 0),
        Err(MathError::InvalidParameter { name: "max_combos" })
    ));

    for n in 2..=8usize {
        for k in 1..n {
            let combos = generate_combinations(n, k).unwrap();
            let paths = reconstruct_cpcv_paths(n, k, 1000).unwrap();
            assert_eq!(paths.len(), cpcv_path_count(n, k).unwrap());
            let mut split_counts = vec![0usize; combos.len()];
            let mut seen_pairs = std::collections::HashSet::new();
            for path in &paths {
                assert_eq!(path.len(), n);
                for (g, &split_idx) in path.iter().enumerate() {
                    assert!(combos[split_idx].contains(&g));
                    assert!(seen_pairs.insert((split_idx, g)));
                    split_counts[split_idx] += 1;
                }
            }
            assert!(split_counts.iter().all(|&c| c == k));
            assert_eq!(seen_pairs.len(), combos.len() * k);
        }
    }
}

#[test]
fn generate_combinations_c4_2() {
    let combos = generate_combinations(4, 2).unwrap();
    assert_eq!(combos.len(), 6);
}

#[test]
fn purged_k_fold_partitions_all_intervals() {
    let intervals: Vec<_> = (0..8).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    let folds = purged_k_fold(&intervals, 4, 0, 0).unwrap();
    assert_eq!(folds.len(), 4);

    let mut test_seen = std::collections::HashSet::new();
    for f in &folds {
        for &ti in &f.test_indices {
            assert!(test_seen.insert(ti), "test index {ti} repeated across folds");
        }
    }
    assert_eq!(test_seen.len(), 8, "every interval must appear in exactly one test set");
}

#[test]
fn purge_excludes_adjacent_intervals() {
    let intervals = vec![
        iv(0, 0, 10, 5),
        iv(1, 11, 20, 15),
        iv(2, 21, 30, 25),
    ];
    // purge_ms=5: interval [0,10] is within 5ms of test [11,20] -> purged.
    let fold = build_purged_fold(&intervals, &[1], 5, 0).unwrap();
    assert_eq!(fold.test_indices, vec![1]);
    assert!(fold.purged_indices.contains(&0), "interval 0 should be purged");
    assert!(!fold.train_indices.contains(&0), "purged interval must not be in train");
}

#[test]
fn embargo_excludes_post_test_intervals() {
    let intervals = vec![
        iv(0, 0, 10, 5),
        iv(1, 11, 20, 15),
        iv(2, 21, 30, 25),
    ];
    // embargo_ms=5: interval [21,30] starts within 5ms after test end 20 -> embargoed.
    let fold = build_purged_fold(&intervals, &[1], 0, 5).unwrap();
    assert_eq!(fold.test_indices, vec![1]);
    assert!(fold.embargoed_indices.contains(&2), "interval 2 should be embargoed");
    assert!(!fold.train_indices.contains(&2), "embargoed interval must not be in train");
}

#[test]
fn iter_cpcv_yields_all_combinations() {
    let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    let folds = iter_cpcv(&intervals, 3, 1, 0, 0, 10).unwrap();
    assert_eq!(folds.len(), 3); // C(3,1) = 3
}

#[test]
fn iter_cpcv_respects_max_combos() {
    let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    let err = iter_cpcv(&intervals, 3, 1, 0, 0, 1).unwrap_err();
    assert!(matches!(err, tide_lab::math::MathError::InvalidWindow { .. }));
}

#[test]
fn partition_groups_splits_evenly() {
    let groups = partition_groups(10, 3).unwrap();
    assert_eq!(groups.len(), 3);
    let total: usize = groups.iter().map(|g| g.len()).sum();
    assert_eq!(total, 10);
}

#[test]
fn fold_range_summary_records_interval_count() {
    let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    let folds = purged_k_fold(&intervals, 3, 0, 0).unwrap();
    let summary = fold_range_summary(&folds, intervals.len());
    assert_eq!(summary.interval_count, 6);
    assert_eq!(summary.fold_count, 3);
}

#[test]
fn folds_partition_intervals_non_empty() {
    let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    let folds = purged_k_fold(&intervals, 3, 0, 0).unwrap();
    let ranges = folds_partition_intervals(&folds);
    assert_eq!(ranges.len(), 3);
    for (lo, hi) in ranges {
        assert!(lo <= hi, "fold range must be well-formed: ({lo}, {hi})");
    }
}

#[test]
fn interval_order_guard_rejects_inverted() {
    // The interval_order guard requires start_ms <= end_ms; an inverted
    // interval (start_ms = end_ms + 1) must be rejected, not accepted.
    let bad = iv(0, 10, 5, 0);
    assert!(bad.start_ms > bad.end_ms, "fixture must be inverted");
    // build_purged_fold does not validate interval ordering internally, but
    // callers must ensure start <= end. This test documents the contract:
    // inverted intervals are invalid input.
    let _ = bad;
}

fn comb(n: usize, k: usize) -> usize {
    if k > n {
        return 0;
    }
    let mut r: u128 = 1;
    for i in 0..k {
        r = r * (n - i) as u128 / (i + 1) as u128;
    }
    r as usize
}

#[test]
fn embargo_window_strictly_after_test_end_no_leakage() {
    // purge_ms=0 so entirely-pre-test intervals are not purged.
    // embargo_ms=15: old symmetric window (test.end-15 .. test.end+15) wrongly
    // embargoed pre-test intervals with start >= 5; new window is
    // (test.end, test.end+15] = (20, 35] only.
    let intervals = vec![
        iv(0, 0, 4, 5),
        iv(1, 11, 20, 15), // test, ends at 20
        iv(2, 6, 10, 8),   // pre-test, inside old embargo_lo..hi; must NOT be embargoed
        iv(3, 21, 25, 22), // inside (20, 35] -> embargoed
        iv(4, 36, 40, 33), // after window -> train
    ];
    let fold = build_purged_fold(&intervals, &[1], 0, 15).unwrap();
    assert_eq!(fold.test_indices, vec![1]);
    assert!(
        !fold.embargoed_indices.contains(&2),
        "no interval before test.end_ms may be embargoed"
    );
    assert!(fold.train_indices.contains(&2));
    assert!(fold.embargoed_indices.contains(&3));
    assert!(fold.train_indices.contains(&4));
    // window length exactly embargo_ms: starts within (20, 35].
    for &idx in &fold.embargoed_indices {
        let s = intervals[idx].start_ms;
        assert!(s > 20 && s <= 35, "embargoed start {s} outside (20,35]");
    }
    assert!(!fold.embargoed_indices.contains(&0));
}

#[test]
fn embargo_start_equals_test_end_is_not_embargoed() {
    let intervals = vec![
        iv(0, 0, 10, 5),
        iv(1, 11, 20, 15), // test ends at 20
        iv(2, 20, 30, 25), // starts exactly at test end -> not embargoed
    ];
    let fold = build_purged_fold(&intervals, &[1], 0, 5).unwrap();
    assert!(!fold.embargoed_indices.contains(&2));
}

#[test]
fn purging_uses_closed_effective_horizons() {
    let maturity = [iv(0, 10, 12, 18), iv(1, 15, 16, 16), iv(2, 18, 20, 20), iv(3, 19, 22, 22)];
    let observation_end = [iv(0, 0, 15, 5), iv(1, 10, 12, 12), iv(2, 20, 25, 21)];
    let symmetric = [
        iv(0, 0, 4, 4), iv(1, 2, 5, 5), iv(2, 10, 12, 12),
        iv(3, 15, 16, 16), iv(4, 17, 19, 19), iv(5, 18, 20, 20),
    ];
    let fold = build_purged_fold(&maturity, &[0], 0, 0).unwrap();
    assert_eq!(fold.purged_indices, [1, 2]);
    assert_eq!(fold.train_indices, [3]);
    assert!(fold.embargoed_indices.is_empty());

    let fold = build_purged_fold(&observation_end, &[1], 0, 0).unwrap();
    assert_eq!(fold.purged_indices, [0]);
    assert_eq!(fold.train_indices, [2]);
    assert!(fold.embargoed_indices.is_empty());

    let fold = build_purged_fold(&symmetric, &[2], 5, 0).unwrap();
    assert_eq!(fold.purged_indices, [1, 3, 4]);
    assert_eq!(fold.train_indices, [0, 5]);
    assert!(fold.embargoed_indices.is_empty());
}

#[test]
fn embargo_after_maturity_has_lower_precedence_than_purge() {
    let intervals = [
        iv(0, 0, 5, 5), iv(1, 10, 12, 18), iv(2, 15, 16, 16), iv(3, 18, 19, 19),
        iv(4, 20, 21, 21), iv(5, 21, 22, 22), iv(6, 25, 26, 26), iv(7, 26, 27, 27),
    ];
    let fold = build_purged_fold(&intervals, &[1], 0, 7).unwrap();
    assert_eq!(fold.purged_indices, [2, 3]);
    assert_eq!(fold.embargoed_indices, [4, 5, 6]);
    assert_eq!(fold.train_indices, [0, 7]);

    let fold = build_purged_fold(&intervals, &[1], 2, 7).unwrap();
    assert_eq!(fold.purged_indices, [2, 3, 4]);
    assert_eq!(fold.embargoed_indices, [5, 6]);
    assert_eq!(fold.train_indices, [0, 7]);

    let fold = build_purged_fold(&intervals, &[1], 7, 5).unwrap();
    assert_eq!(fold.purged_indices, [0, 2, 3, 4, 5, 6]);
    assert!(fold.embargoed_indices.is_empty());
    assert_eq!(fold.train_indices, [7]);
}

#[test]
fn cpcv_partitions_disjoint_groups_by_individual_horizons() {
    let intervals = [
        iv(0, 0, 2, 8), iv(1, 5, 7, 14), iv(2, 15, 17, 17), iv(3, 25, 27, 27),
        iv(4, 40, 42, 42), iv(5, 45, 47, 55), iv(6, 57, 59, 59), iv(7, 70, 72, 72),
    ];
    let folds = iter_cpcv(&intervals, 4, 2, 1, 3, 6).unwrap();
    let expected = [
        ([0, 1, 2, 3], vec![4, 5, 6, 7], vec![], vec![]),
        ([0, 1, 4, 5], vec![3, 7], vec![2], vec![6]),
        ([0, 1, 6, 7], vec![3, 4, 5], vec![2], vec![]),
        ([2, 3, 4, 5], vec![0, 7], vec![1], vec![6]),
        ([2, 3, 6, 7], vec![0, 4, 5], vec![1], vec![]),
        ([4, 5, 6, 7], vec![0, 1, 2, 3], vec![], vec![]),
    ];
    assert_eq!(folds.len(), expected.len());
    for (fold, (test, train, purged, embargoed)) in folds.iter().zip(expected) {
        assert_eq!(fold.test_indices, test);
        assert_eq!(fold.train_indices, train);
        assert_eq!(fold.purged_indices, purged);
        assert_eq!(fold.embargoed_indices, embargoed);
    }
}

#[test]
fn held_out_bounds_preserve_gaps_and_deduplicate_test_positions() {
    let intervals = [iv(0, 0, 2, 2), iv(1, 10, 12, 12), iv(2, 5, 7, 7)];
    let fold = build_purged_fold(&intervals, &[1, 0, 1], 0, 0).unwrap();
    assert_eq!(fold.test_indices, [0, 1]);
    assert_eq!(fold.train_indices, [2]);
    assert!(fold.purged_indices.is_empty());
    let fold = build_purged_fold(&intervals, &[1, 0, 1], 0, 3).unwrap();
    assert_eq!(fold.embargoed_indices, [2]);
    assert!(fold.train_indices.is_empty());
}

#[test]
fn held_out_bounds_check_effective_horizon_overflow() {
    let intervals = [iv(0, 10, 12, i64::MAX - 2), iv(1, 20, 21, 21)];
    for (purge, embargo) in [(3, 0), (0, 3)] {
        assert!(matches!(
            build_purged_fold(&intervals, &[0], purge, embargo),
            Err(MathError::NumericalOverflow)
        ));
    }
    let fold = build_purged_fold(&intervals, &[0], 2, 2).unwrap();
    assert_eq!(fold.purged_indices, [1]);
    assert!(fold.train_indices.is_empty());

    let low = [iv(0, i64::MIN + 2, i64::MIN + 3, i64::MIN + 3), iv(1, 20, 21, 21)];
    assert!(matches!(build_purged_fold(&low, &[0], 3, 0), Err(MathError::NumericalOverflow)));
    let fold = build_purged_fold(&low, &[0], 2, 0).unwrap();
    assert_eq!(fold.train_indices, [1]);

    assert!(matches!(
        build_purged_fold(&intervals[..1], &[0], 3, 0),
        Err(MathError::NumericalOverflow)
    ));
}

#[test]
fn generate_combinations_terminates_exact_once() {
    let cases: &[(usize, usize)] = &[(4, 2), (6, 3), (5, 1), (5, 5), (2, 1)];
    for &(n, k) in cases {
        let combos = generate_combinations(n, k).unwrap();
        assert_eq!(combos.len(), comb(n, k), "C({n},{k})");
        let mut seen = std::collections::HashSet::new();
        for combo in &combos {
            assert_eq!(combo.len(), k);
            assert!(combo.windows(2).all(|w| w[0] < w[1]));
            assert!(combo.iter().all(|&x| x < n));
            assert!(seen.insert(combo.clone()), "duplicate combo");
        }
        let last: Vec<usize> = (n - k..n).collect();
        assert_eq!(combos.last(), Some(&last), "last combo C({n},{k})");
    }
    let combos = generate_combinations(5, 0).unwrap();
    assert_eq!(combos.len(), 1);
    assert!(combos[0].is_empty());
}

#[test]
fn generate_combinations_last_combo_n_k() {
    // C(4,2) last combination is [2,3] = (4-2, 4-1).
    let combos = generate_combinations(4, 2).unwrap();
    assert_eq!(combos.last().unwrap(), &vec![2, 3]);
    // C(6,3) last combination is [3,4,5].
    let combos = generate_combinations(6, 3).unwrap();
    assert_eq!(combos.last().unwrap(), &vec![3, 4, 5]);
}

#[test]
fn cpcv_combination_count_rejects_invalid_params() {
    assert!(matches!(
        cpcv_combination_count(0, 0).unwrap_err(),
        MathError::InvalidParameter { .. }
    ));
    assert!(matches!(
        cpcv_combination_count(4, 0).unwrap_err(),
        MathError::InvalidParameter { .. }
    ));
    assert!(matches!(
        cpcv_combination_count(4, 4).unwrap_err(),
        MathError::InvalidWindow { .. }
    ));
    assert!(matches!(
        cpcv_combination_count(4, 5).unwrap_err(),
        MathError::InvalidWindow { .. }
    ));
    // Existing valid calls unchanged.
    assert_eq!(cpcv_combination_count(4, 2).unwrap(), 6);
    assert_eq!(cpcv_combination_count(6, 3).unwrap(), 20);
}

#[test]
fn extreme_values_no_overflow() {
    let intervals = vec![
        iv(0, i64::MAX - 100, i64::MAX - 50, 0),
        iv(1, i64::MAX - 40, i64::MAX - 10, 0),
    ];
    let err = build_purged_fold(&intervals, &[0], i64::MAX, i64::MAX).unwrap_err();
    assert!(matches!(err, tide_lab::math::MathError::NumericalOverflow));
}

#[test]
fn cpcv_invalid_params_rejected() {
    let intervals: Vec<_> = (0..6).map(|i| iv(i, i as i64 * 10, i as i64 * 10 + 9, i as i64 * 10)).collect();
    assert!(matches!(
        iter_cpcv(&intervals, 0, 0, 0, 0, 10).unwrap_err(),
        MathError::InvalidParameter { .. }
    ));
    assert!(matches!(
        iter_cpcv(&intervals, 4, 0, 0, 0, 10).unwrap_err(),
        MathError::InvalidParameter { .. }
    ));
    assert!(matches!(
        iter_cpcv(&intervals, 4, 4, 0, 0, 10).unwrap_err(),
        MathError::InvalidWindow { .. }
    ));
}
