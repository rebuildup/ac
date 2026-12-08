use std::io::Read;
use std::str::FromStr;

fn read<T: FromStr>() -> T {
    std::io::stdin()
        .lock()
        .bytes()
        .map(|b| b.unwrap() as char)
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| !c.is_whitespace())
        .collect::<String>()
        .parse()
        .ok()
        .unwrap()
}

fn main() {
    let n = read::<usize>();
    let m = read::<usize>();
    // Compute-only loop over the same bound: it reads no input and must
    // not claim the spec `Repeat` position ahead of the real reader loop.
    let mut acc = 0usize;
    for i in 0..n {
        acc += i;
    }
    let mut total = 0usize;
    for _ in 0..n {
        total += read::<usize>();
    }
    let mut total2 = 0usize;
    for _ in 0..m {
        total2 += read::<usize>();
    }
    println!("{acc} {total} {total2}");
}
