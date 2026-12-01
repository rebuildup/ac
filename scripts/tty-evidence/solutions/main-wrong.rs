use std::io::{self, Read};

// Intentionally wrong solver for abc351_b (Product): multiplies only
// the first n-1 numbers, so every sample with n >= 2 fails and the
// test screen shows a first-diff verdict.
fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let mut it = input.split_whitespace();
    let n: usize = it.next().expect("n").parse().expect("n int");
    let mut acc: i64 = 1;
    for _ in 1..n {
        acc *= it.next().expect("a").parse::<i64>().expect("a int");
    }
    println!("{acc}");
}
