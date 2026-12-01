use std::io::{self, Read};

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    let grid: Vec<Vec<char>> = input
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim().chars().collect())
        .collect();
    let (mut ar, mut ac) = (0usize, 0usize);
    let (mut dr, mut dc) = (0usize, 0usize);
    for (r, row) in grid.iter().enumerate() {
        for (c, &ch) in row.iter().enumerate() {
            match ch {
                'A' => {
                    ar = r;
                    ac = c;
                }
                'D' => {
                    dr = r;
                    dc = c;
                }
                _ => {}
            }
        }
    }
    if ar.abs_diff(dr) + ac.abs_diff(dc) == 1 {
        println!("Yes");
    } else {
        println!("No");
    }
}
