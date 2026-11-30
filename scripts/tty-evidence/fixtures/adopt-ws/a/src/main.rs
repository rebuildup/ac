use std::io::{self, Read};

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let mut it = input.split_whitespace();
    let n: usize = it.next().expect("n").parse().expect("n int");
    let mut sum: i64 = 0;
    for _ in 0..n {
        sum += it.next().expect("a").parse::<i64>().expect("a int");
    }
    println!("{sum}");
}
