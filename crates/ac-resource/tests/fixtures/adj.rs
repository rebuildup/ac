fn build(m: usize, u: usize, v: usize) -> i64 {
    let mut g: Vec<Vec<i32>> = Vec::new();
    for _ in 0..m {
        g.push(Vec::new());
    }
    let mut i = 0usize;
    while i < m {
        g[u].push(v as i32);
        g[v].push(u as i32);
        i += 1;
    }
    let mut total = 0i64;
    for i in 0..m {
        total += g[i].len() as i64;
    }
    total
}

fn main() {
    let _ = build(3, 0, 1);
}
