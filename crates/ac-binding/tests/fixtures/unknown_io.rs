use std::io::{self, Read, Write};

fn main() {
    let stdin = io::stdin();
    let mut lock = stdin.lock();
    let mut out = io::stdout().lock();
    // io::copy is not a contracted S0 path: must stay Opaque.
    io::copy(&mut lock, &mut out).unwrap();
    let mut buf = [0u8; 4];
    lock.read_exact(&mut buf).unwrap();
}
