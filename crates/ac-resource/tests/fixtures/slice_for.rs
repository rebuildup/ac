fn sum_local() -> i64 {
    let mut nums: Vec<i64> = Vec::new();
    nums.push(1);
    nums.push(2);
    nums.push(3);
    let mut total = 0i64;
    for x in &nums {
        total += *x;
    }
    total
}
fn sum_slice(v: &[i64]) -> i64 {
    let mut total = 0i64;
    for x in v {
        total += *x;
    }
    total
}
fn main() {
    let mut nums: Vec<i64> = Vec::new();
    nums.push(10);
    nums.push(20);
    println!("{} {}", sum_local(), sum_slice(&nums));
}
