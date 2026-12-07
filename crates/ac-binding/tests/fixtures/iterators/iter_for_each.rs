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

fn consume_all(n: usize) {
    (0..n).for_each(|_| {
        let _x = read::<usize>();
    });
}

fn main() {
    let n = read::<usize>();
    consume_all(n);
    println!("done");
}
