fn bump(x: i64) -> i64 { x }
fn main() {
    let mut i = 0i64;
    while i < 3 {
        bump(i);
        i = i + 1;
    }
}
