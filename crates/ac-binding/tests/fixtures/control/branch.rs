use std::io::{self, BufRead, Write};

fn main() {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let t: i64 = lines.next().unwrap().unwrap().trim().parse().unwrap();
    for _ in 0..t {
        let line = lines.next().unwrap().unwrap();
        let mut it = line.split_whitespace();
        let a: i64 = it.next().unwrap().parse().unwrap();
        let b: i64 = it.next().unwrap().parse().unwrap();
        if a < b {
            println!("{}", b - a);
        } else {
            println!("{}", a + b);
        }
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out, "done").unwrap();
    out.flush().unwrap();
}
