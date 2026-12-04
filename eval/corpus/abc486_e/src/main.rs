#![allow(unused_imports)]
#![allow(unused_macros)]
#![allow(dead_code)]
#![allow(non_snake_case)]

use itertools::{Itertools, iproduct};
use memoise::memoise;
use num_integer::gcd;
use proconio::input;
use proconio::marker::{Bytes, Chars, Usize1};
use rand::Rng;
use std::cmp::{Ordering, Reverse, max, min};
use std::collections::btree_map::Entry;
use std::collections::{
    BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque,
};
use std::io::{BufWriter, Write, stdout};
use std::mem::swap;
use std::ops::Bound::{self, Excluded, Included, Unbounded};

#[allow(unused_variables)]
fn main() {
    input! {
        t: usize,
    }
    for _ in 0..t {
        input! {
            n: usize, m: usize,
            mut UVC: [(Usize1, Usize1, i64); m],
        }
        let mut c_vals = vec![];
        for &(u, v, c) in &UVC {
            c_vals.push(c);
        }
        let cc = CoordinateCompression::new(c_vals);
        let mut edges = vec![vec![]; cc.size()];
        for &(u, v, c) in &UVC {
            edges[cc.compress(&c)].push((u, v));
        }
        let mut max_costs = vec![0; n];
        for i in (0..edges.len()).rev() {
            let cost = cc.decompress(i);
            let mut to_updates = BTreeMap::new();
            for &(u, v) in &edges[i] {
                for (u, v) in vec![(u, v), (v, u)] {
                    if !to_updates.contains_key(&u) {
                        to_updates.insert(u, max_costs[v] + cost);
                    } else {
                        let val = to_updates.get_mut(&u).unwrap();
                        *val = max(*val, max_costs[v] + cost);
                    }
                }
            }
            for (u, val) in to_updates {
                max_costs[u] = max(max_costs[u], val);
            }
        }
        println!("{}", max_costs.iter().max().unwrap());
    }
}

const INF_I64: i64 = 1 << 60;
const INF_USIZE: usize = 1 << 60;
const INF_F64: f64 = 1e18;
const INF_I128: i128 = 1 << 120;
const DIR4: [(isize, isize); 4] = [(0, 1), (0, -1), (1, 0), (-1, 0)];
#[rustfmt::skip]
const DIR8: [(isize, isize); 8] = [(0, 1), (0, -1), (1, 0), (-1, 0), (1, 1), (1, -1), (-1, 1), (-1, -1)];
const C998244353: u64 = 998244353;
const C1000000007: u64 = 1000000007;

#[macro_export]
#[cfg(debug_assertions)] // for debug build
macro_rules! md { // stands for my_dbg
    ($($arg:expr),* $(,)?) => {{
        eprint!("[{}:{}] ", file!(), line!());

        let mut _first = true;
        $(
            if !_first {
                eprint!(", ");
            }
            eprint!("{}: {}", stringify!($arg), $arg);
            _first = false;
        )*
        eprintln!();
    }};
}

#[macro_export]
#[cfg(not(debug_assertions))] // for release build
macro_rules! md {
    ($($arg:expr),* $(,)?) => {{
        // do nothing
    }};
}

trait AsciiExt {
    fn to_idx(self) -> usize;
}

impl AsciiExt for char {
    fn to_idx(self) -> usize {
        (self as u8 - b'a') as usize
    }
}

impl AsciiExt for u8 {
    fn to_idx(self) -> usize {
        (self - b'a') as usize
    }
}

trait UsizeExt {
    fn to_char(self) -> char;
}

impl UsizeExt for usize {
    fn to_char(self) -> char {
        (self as u8 + b'a') as char
    }
}

// The implementations below were created using generative AI before the contest and published at
// https://github.com/mutekichi/atcoder_rust.
// These implementations may have been modified after being copied.
// FOR TEMPLATE INJECTIONS

/// Coordinate Compression (Zaatsu)
///
/// Compresses a set of values into indices [0, N-1] preserving order.
///
/// # Examples
///
/// ```
/// use atcoder_rust::template::utils::coordinate_compression::CoordinateCompression;
///
/// let data = vec![100, 2, 100, 50, 2];
/// let cc = CoordinateCompression::new(data);
///
/// assert_eq!(cc.size(), 3); // {2, 50, 100}
/// assert_eq!(cc.compress(&2), 0);
/// assert_eq!(cc.compress(&50), 1);
/// assert_eq!(cc.compress(&100), 2);
/// assert_eq!(cc.decompress(1), 50);
/// ```
#[derive(Debug, Clone)]
pub struct CoordinateCompression<T> {
    pub xs: Vec<T>,
}

impl<T: Ord + Clone + Copy> CoordinateCompression<T> {
    /// Constructs a new `CoordinateCompression` from a vector of values.
    ///
    /// Duplicates are removed and the values are sorted.
    pub fn new(mut data: Vec<T>) -> Self {
        data.sort();
        data.dedup();
        CoordinateCompression { xs: data }
    }

    /// Returns the compressed index for the given value.
    ///
    /// # Panics
    /// Panics if the value is not found (use `binary_search` directly if handling missing values).
    pub fn compress(
        &self,
        val: &T,
    ) -> usize {
        self.xs
            .binary_search(val)
            .expect("Value not found in compressed coordinates")
    }

    /// Returns the original value for the given compressed index.
    pub fn decompress(
        &self,
        i: usize,
    ) -> T {
        self.xs[i]
    }

    /// Returns the number of unique values.
    pub fn size(&self) -> usize {
        self.xs.len()
    }
}
