use std::io::{self, BufRead, BufReader, Read, Write};

fn main() {
    let stdin = io::stdin();
    let mut lock = stdin.lock();
    let mut line = String::new();
    lock.read_line(&mut line).unwrap();
    let mut br = BufReader::new(lock);
    let mut s = String::new();
    br.read_to_string(&mut s).unwrap();
    let mut v = Vec::new();
    br.read_to_end(&mut v).unwrap();
    let mut out = io::BufWriter::new(io::stdout());
    write!(out, "x").unwrap();
    out.flush().unwrap();
}
