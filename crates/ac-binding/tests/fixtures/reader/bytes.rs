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
    let mut total = 0usize;
    for _ in 0..n {
        let x = read::<usize>();
        total += x;
    }
    println!("{total}");
}
