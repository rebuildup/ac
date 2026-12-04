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

fn call_it<F: FnMut() -> i64>(mut f: F) -> i64 {
    f()
}

fn main() {
    let n = read::<usize>();
    let mut acc = 0i64;
    for _ in 0..n {
        acc += call_it(|| read::<i64>());
    }
    println!("{acc}");
}
