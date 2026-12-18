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

fn pure_terminals() -> i64 {
    let mut m = std::collections::HashMap::new();
    m.insert(1i64, 10i64);
    let a = Some(2i64).map_or(0, |x| x + 1);
    let b = None::<i64>.unwrap_or_else(|| 5);
    let c = i64::from(Some(3i64).is_some_and(|x| x > 0));
    m.entry(1).and_modify(|v| *v += 1).or_insert(0);
    a + b + c + *m.get(&1).unwrap()
}

fn main() {
    let n = read::<usize>();
    let mut acc = 0i64;
    for _ in 0..n {
        acc += pure_terminals();
    }
    println!("{acc}");
}
