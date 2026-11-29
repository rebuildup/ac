fn add(a: i64, b: i64) -> i64 {
    a + b
}

fn classify(x: i64) -> i64 {
    if x < 0 {
        -1
    } else if x == 0 {
        0
    } else {
        1
    }
}

fn main() {
    let mut sum = 0i64;
    let mut i = 0i64;
    while i < 10 {
        sum += add(i, 1);
        i += 1;
    }
    let v = [1i32, 2, 3];
    let s = classify(sum) + v[1] as i64;
    println!("{s}");
}
