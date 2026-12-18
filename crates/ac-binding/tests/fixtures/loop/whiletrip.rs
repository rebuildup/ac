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
    // Affine-count while loop: `i` is a header phi stepping +1 from 0,
    // guarded by `i < n`. The trip equals `n` and must verify `Exact`.
    let mut total = 0usize;
    let mut i = 0usize;
    while i < n {
        total += read::<usize>();
        i += 1;
    }
    println!("{total}");
}
