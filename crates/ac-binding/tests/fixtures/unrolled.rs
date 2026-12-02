use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().lock().read_to_string(&mut input).unwrap();
    let mut lines = input.lines();
    for _ in 0..5 {
        let _s = lines.next().unwrap();
    }
}
