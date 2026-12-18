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

fn total(n: usize) -> usize {
    (0..n).map(|_| read::<usize>()).sum()
}

fn main() {
    let n = read::<usize>();
    let t = total(n);
    println!("{t}");
}
