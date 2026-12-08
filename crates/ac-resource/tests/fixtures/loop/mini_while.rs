fn count_up(n: usize) -> i64 {
    let mut i = 0usize;
    let mut s = 0i64;
    while i < n {
        s += i as i64;
        i += 1;
    }
    s
}
fn main() { let _ = count_up(10); }
