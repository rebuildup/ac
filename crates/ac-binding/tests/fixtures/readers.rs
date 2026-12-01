use std::io::{self, BufRead, BufReader, Read, Write};

fn main() {
    // stdin().read_line (Stdin inherent)
    let stdin = io::stdin();
    let mut s1 = String::new();
    stdin.read_line(&mut s1).unwrap();
    // StdinLock::read_line
    let mut lock = stdin.lock();
    let mut s2 = String::new();
    lock.read_line(&mut s2).unwrap();
    // BufRead::read_line on BufReader
    let mut br = BufReader::new(lock);
    let mut s3 = String::new();
    br.read_line(&mut s3).unwrap();
    // Read::read_to_string on StdinLock
    let mut s4 = String::new();
    br.read_to_string(&mut s4).unwrap();
    // stdout lock + writeln!/write!
    let mut out = io::stdout().lock();
    writeln!(out, "a").unwrap();
    write!(out, "b").unwrap();
    out.flush().unwrap();
    // stdout() direct write_all
    let mut so = io::stdout();
    so.write_all(b"c").unwrap();
    so.flush().unwrap();
}
