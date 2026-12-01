use std::io::{self, Read};
use std::str::FromStr;

struct Scanner {
    input: Vec<u8>,
    index: usize,
}

impl Scanner {
    fn new() -> Self {
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input).unwrap();
        Self { input, index: 0 }
    }

    fn next<T: FromStr>(&mut self) -> T {
        while self.index < self.input.len()
            && self.input[self.index].is_ascii_whitespace()
        {
            self.index += 1;
        }
        let start = self.index;
        while self.index < self.input.len()
            && !self.input[self.index].is_ascii_whitespace()
        {
            self.index += 1;
        }
        self.input[start..self.index]
            .iter()
            .map(|&b| b as char)
            .collect::<String>()
            .parse()
            .ok()
            .unwrap()
    }
}

fn main() {
    let mut sc = Scanner::new();
    let n = sc.next::<usize>();
    let mut total = 0usize;
    for _ in 0..n {
        total += sc.next::<usize>();
    }
    println!("{total}");
}
