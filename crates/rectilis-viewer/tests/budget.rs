// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_viewer::budget::ViewerBudget;

#[test]
fn budget_split_sums_within_total() {
    for total in [
        1u64 << 30,
        (1 << 30) + 1,
        1_000_000_007 + (1 << 30),
        2 << 30,
        u64::MAX,
    ] {
        let b = ViewerBudget::split(total).expect("above the minimum");
        assert_eq!(b.total, total);
        let sum = [
            b.build,
            b.scenes,
            b.gpu,
            b.queries,
            b.query_cache,
            b.skeleton,
        ]
        .iter()
        .map(|&x| u128::from(x))
        .sum::<u128>();
        assert!(sum <= u128::from(total), "{sum} > {total}");
        // Rounding loses fewer than six bytes.
        assert!(
            u128::from(total) - sum < 6,
            "{total}: lost {}",
            u128::from(total) - sum
        );
    }
}

#[test]
fn budget_shares_follow_the_fractions() {
    let b = ViewerBudget::split(2 << 30).unwrap();
    assert_eq!(b.build, 1 << 30);
    assert_eq!(b.scenes, 256 << 20);
    assert_eq!(b.gpu, 256 << 20);
    assert_eq!(b.queries, 256 << 20);
    assert_eq!(b.query_cache, 128 << 20);
    assert_eq!(b.skeleton, 128 << 20);
}

#[test]
fn budget_below_minimum_is_error() {
    assert!(ViewerBudget::split(0).is_err());
    assert!(ViewerBudget::split((1 << 30) - 1).is_err());
    assert!(
        ViewerBudget::split(256 << 20).is_err(),
        "the old minimum is refused now"
    );
    let msg = ViewerBudget::split(1 << 20).unwrap_err();
    assert!(msg.contains("--memory-budget"), "{msg}");
    assert!(msg.contains("1 GiB"), "{msg}");
    assert!(ViewerBudget::split(1 << 30).is_ok());
    // The headless floor is the engine's own: it has none here.
    assert_eq!(ViewerBudget::split_unchecked(256 << 20).total, 256 << 20);
}
