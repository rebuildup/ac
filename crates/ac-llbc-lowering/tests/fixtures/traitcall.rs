fn total<A: AsRef<[u8]>>(a: A) -> usize {
    let mut n = 0usize;
    for &b in a.as_ref() {
        n += b as usize;
    }
    n
}

fn apply(f: fn(u8) -> u8, x: u8) -> u8 {
    f(x)
}

fn id(x: u8) -> u8 {
    x
}

fn main() {
    let v = [1u8, 2, 3];
    let _ = total(v);
    let _ = apply(id, 7);
}
