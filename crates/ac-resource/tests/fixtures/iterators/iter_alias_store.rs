#[derive(Clone)]
struct P {
    v: i64,
}

fn fill(src: &[i64], dst: &mut Vec<P>) -> i64 {
    let mut s = 0i64;
    let n = dst.len();
    for (i, &x) in src.iter().enumerate() {
        dst[i % n].v = x;
        s += x;
    }
    s
}

fn main() {
    let src = vec![1i64, 2, 3];
    let mut dst = vec![P { v: 0 }; 4];
    let _ = fill(&src, &mut dst);
}
