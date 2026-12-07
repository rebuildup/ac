fn sum_range(n: usize) -> i64 {
    let mut s = 0i64;
    for i in 0..n {
        s += i as i64;
    }
    s
}
fn main() { let _ = sum_range(10); }
