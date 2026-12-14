//! Reward splitting: the money part of "paid by utility".

use qwill_chain::{split, POINTS_PROPOSE, POINTS_VOTE, REWARD_PER_SEAT};

/// One slot's pool on a four-seat testnet.
const POOL: u128 = 4 * REWARD_PER_SEAT;
use qwill_contracts::Address;

const A: Address = Address([1; 20]);
const B: Address = Address([2; 20]);
const C: Address = Address([3; 20]);

fn total(shares: &[(Address, u128)]) -> u128 {
    shares.iter().map(|(_, amount)| amount).sum()
}

fn amount_of(shares: &[(Address, u128)], who: Address) -> u128 {
    shares
        .iter()
        .find(|(a, _)| *a == who)
        .map_or(0, |(_, x)| *x)
}

#[test]
fn equal_points_get_equal_shares() {
    let shares = split(900, &[(A, 10), (B, 10), (C, 10)], A);
    assert_eq!(shares, vec![(A, 300), (B, 300), (C, 300)]);
}

#[test]
fn shares_follow_points() {
    let shares = split(1000, &[(A, 10), (B, 10), (C, 30)], A);
    assert_eq!(amount_of(&shares, A), 200);
    assert_eq!(amount_of(&shares, B), 200);
    assert_eq!(amount_of(&shares, C), 600);
}

#[test]
fn leftover_coins_go_to_the_named_validator_and_the_total_is_exact() {
    // 1000 / 3 leaves one coin.
    let shares = split(1000, &[(A, 10), (B, 10), (C, 10)], B);
    assert_eq!(total(&shares), 1000);
    assert_eq!(amount_of(&shares, A), 333);
    assert_eq!(amount_of(&shares, B), 334);
    assert_eq!(amount_of(&shares, C), 333);
}

#[test]
fn the_total_is_always_the_pool() {
    for pool in [0, 1, 7, 999, 1000, 1001, u128::from(u64::MAX)] {
        for points in [[1, 1, 1], [1, 2, 3], [10, 20, 70], [0, 5, 9], [13, 0, 0]] {
            let entries = [(A, points[0]), (B, points[1]), (C, points[2])];
            // Dust must go to someone who earned points.
            let dust_to = entries.iter().find(|(_, p)| *p > 0).unwrap().0;
            let shares = split(pool, &entries, dust_to);
            assert_eq!(total(&shares), pool, "pool {pool}, points {points:?}");
        }
    }
}

#[test]
fn nobody_with_zero_points_is_paid() {
    let shares = split(1000, &[(A, 0), (B, 10)], B);
    assert_eq!(amount_of(&shares, A), 0);
    assert_eq!(amount_of(&shares, B), 1000);
}

#[test]
fn no_points_means_no_payout() {
    assert!(split(1000, &[], A).is_empty());
    assert!(split(1000, &[(A, 0), (B, 0)], A).is_empty());
}

#[test]
fn enormous_pools_do_not_overflow() {
    // Points here are small, as they are on the chain. (The formula is safe
    // while points fit in 32 bits; see the note in rewards.rs.)
    let pool = u128::MAX / 2;
    let shares = split(pool, &[(A, 7), (B, 13), (C, u32::MAX.into())], C);
    assert_eq!(total(&shares), pool);
}

#[test]
fn the_real_numbers_make_a_present_validator_beat_an_absent_one() {
    // Three vote and one of them also proposes; the fourth is absent.
    let entries = [
        (A, POINTS_VOTE),
        (B, POINTS_VOTE),
        (C, POINTS_VOTE + POINTS_PROPOSE),
    ];
    let shares = split(POOL, &entries, C);
    assert_eq!(total(&shares), POOL);
    assert!(amount_of(&shares, C) > amount_of(&shares, A));
    assert_eq!(amount_of(&shares, A), amount_of(&shares, B));
    // The absent validator has no entry at all.
    assert_eq!(amount_of(&shares, Address([4; 20])), 0);
}
