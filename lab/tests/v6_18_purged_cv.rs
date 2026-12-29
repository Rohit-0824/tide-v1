//! V6-18 / KILO-12: Integration tests for purged/embargoed K-Fold and CPCV folds.
//! Cross-checks Rust semantics against Python qualification.py oracle and
//! known combinatorial counts C(4,2)=6, C(6,3)=20, path counts 3/10.

use tide_lab::math::purged_cv::{
    build_purged_fold, cpcv_combination_count, cpcv_path_count, fold_range_summary,
    folds_partition_intervals, generate_combinations, iter_cpcv, partition_groups, purged_k_fold,
    ObservationInterval,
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
fn cpcv_path_count_matches_group_appearances() {
    assert_eq!(cpcv_path_count(4, 2).unwrap(), 3);
    assert_eq!(cpcv_path_count(6, 3).unwrap(), 10);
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
    let intervals = [iv(0, 10, 5, 10), iv(1, 11, 15, 15)];
    assert!(matches!(
        build_purged_fold(&intervals, &[1], 0, 0),
        Err(MathError::InvalidParameter { name: "interval bounds" })
    ));
}

#[test]
fn purge_excludes_training_labels_unavailable_at_test_start() {
    let intervals = [iv(0, 0, 4, 15), iv(1, 10, 12, 12), iv(2, 20, 25, 25)];
    let fold = build_purged_fold(&intervals, &[1], 0, 0).unwrap();
    assert_eq!(fold.purged_indices, vec![0]);
    assert_eq!(fold.train_indices, vec![2]);
    assert!(build_purged_fold(&intervals, &[1], -1, 0).is_err());
    assert!(build_purged_fold(&intervals, &[1], 0, -1).is_err());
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

#[test]
fn cpcv_count_agrees_with_small_exhaustive_group_appearances() {
    for n in 2..=8 {
        for k in 1..n {
            let combos = generate_combinations(n, k).unwrap();
            let paths = cpcv_path_count(n, k).unwrap();
            assert_eq!(combos.len(), cpcv_combination_count(n, k).unwrap());
            assert_eq!(k * combos.len(), n * paths);
            for group in 0..n {
                assert_eq!(combos.iter().filter(|combo| combo.contains(&group)).count(), paths);
            }
        }
    }
    assert_eq!(cpcv_combination_count(200, 199).unwrap(), 200);
}

#[test]
fn cpcv_rejects_large_combination_space_before_enumeration() {
    let intervals: Vec<_> = (0..40).map(|i| iv(i, i as i64 * 10, i as i64 * 10, i as i64 * 10)).collect();
    assert!(matches!(
        iter_cpcv(&intervals, 40, 20, 0, 0, 1),
        Err(MathError::InvalidWindow { series_len: 1, .. }) | Err(MathError::NumericalOverflow)
    ));
}

#[test]
fn agents_math_eval_executes_purged_cv_and_cpcv_commands() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_agents"))
        .arg("--math-eval")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let frames = "0,4,4 | 10,14,14 | 20,24,24 | 30,34,34";
    write!(
        child.stdin.take().unwrap(),
        "PURGED_CV 2  0\t0 {frames}\nCPCV 4 2 0 0 6 {frames}\n"
    ).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("OK_FOLDS 2 "), "{stdout}");
    assert!(lines[1].starts_with("OK_FOLDS 6 "), "{stdout}");
}
