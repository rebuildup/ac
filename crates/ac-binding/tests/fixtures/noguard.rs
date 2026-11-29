use std::io::{self, Read};

fn main() {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).unwrap();
    // Fixed-position slice parse: no whitespace-scan loops, so the
    // index-scanner token contract must NOT fire.
    let t: i32 = input[0..2]
        .iter()
        .map(|&b| b as char)
        .collect::<String>()
        .parse()
        .unwrap();
    println!("{t}");
}
