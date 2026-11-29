fn classify(x: i64) -> i64 {
    match x {
        0 => 1,
        1 | 2 => 2,
        _ => 3,
    }
}
fn main() { classify(1); }
