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

fn collect_io(n: usize) -> Vec<usize> {
    (0..n).map(|_| read::<usize>()).collect()
}

fn main() {
    let n = read::<usize>();
    let a = collect_io(n);
    let mut total = 0usize;
    for x in &a {
        total += x;
    }
    println!("{total}");
}
