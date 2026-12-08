use std::collections::{BTreeSet, HashSet};

fn build_hashset(n: usize) -> HashSet<usize> {
    HashSet::from_iter(0..n)
}

fn build_btreeset(n: usize) -> BTreeSet<usize> {
    BTreeSet::from_iter(0..n)
}

fn build_vec(n: usize) -> Vec<usize> {
    Vec::from_iter(0..n)
}

fn main() {
    let n = 10usize;
    let s = build_hashset(n);
    let b = build_btreeset(n);
    let v = build_vec(n);
    let mut total = 0usize;
    for x in &v {
        total += x;
    }
    for x in &s {
        total += x;
    }
    for x in &b {
        total += x;
    }
    println!("{total}");
}
