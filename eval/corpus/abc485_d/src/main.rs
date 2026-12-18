use std::prelude::rust_2024::*;
use std::io::prelude::*;

#[allow(unused_imports)]
use std::{
    collections::*, ops::{*, Bound::*}, cmp::*,
    rc::*, cell::*,
};

#[cfg(not(debug_assertions))]
macro_rules! debug {
    ( $($x:tt)* ) => {};
}

#[cfg(debug_assertions)]
macro_rules! debug {
    () => {
        eprintln!("[@{}]", line!())
    };
    ($val:expr $(,)?) => {
        match $val {
            ref tmp => {
                eprintln!("[@{}] {} = {:?}",
                    line!(), stringify!($val), &tmp);
                tmp
            }
        }
    };
    ($($val:expr),+ $(,)?) => {
        ($(debug!($val)),+,)
    };
}

struct StdIo<'a> {
    tokens: std::str::SplitWhitespace<'a>,
    delim: Option<bool>,
    en_delim: bool,
}

#[allow(dead_code)]
impl<'a> StdIo<'a> {
    fn new(placeholder: &'a mut String) -> Self {
        placeholder.clear();
        std::io::stdin().read_to_string(placeholder).unwrap();
        StdIo {
            tokens: placeholder.split_whitespace(),
            delim: None,
            en_delim: true,
        }
    }
    fn new_line(placeholder: &'a mut String) -> Self {
        placeholder.clear();
        std::io::stdin().read_line(placeholder).unwrap();
        StdIo {
            tokens: placeholder.split_whitespace(),
            delim: None,
            en_delim: true,
        }
    }
    fn en_delim(&mut self, en: bool) {
        self.en_delim = en;
    }
    fn next_string(&mut self) -> String {
        self.tokens.next().unwrap().to_string()
    }
    fn next_bytes(&mut self) -> Vec<u8> {
        self.tokens.next().unwrap().as_bytes().to_vec()
    }
    fn next<T>(&mut self) -> T
    where T: std::str::FromStr, T::Err: std::fmt::Debug {
        self.tokens.next().unwrap().parse().unwrap()
    }
    fn collect<T, C>(&mut self, n: usize) -> C
    where T: std::str::FromStr, T::Err: std::fmt::Debug, C: FromIterator<T> {
        (0..n).map(|_| self.next()).collect()
    }
    fn put<T>(&mut self, val: T)
    where T: std::fmt::Display {
        if let Some(delim) = self.delim {
            if delim || self.en_delim {
                std::io::stdout().write_fmt(format_args!(" ")).unwrap();
            }
        }
        std::io::stdout().write_fmt(format_args!("{}", val)).unwrap();
        self.delim = if self.en_delim {Some(true)} else {Some(false)};
    }
    fn puti<A, T>(&mut self, val: A)
    where A: AsRef<[T]>, T: std::fmt::Display {
        for i in val.as_ref() {
            self.put(i);
        }
    }
    fn putn(&mut self) {
        std::io::stdout().write_fmt(format_args!("\n")).unwrap();
        std::io::stdout().flush().unwrap();
        self.delim = None;
    }
    fn puty(&mut self, yes: bool) {
        if yes {
            self.put("Yes");
        }
        else {
            self.put("No");
        }
        self.putn();
    }
}

//#############################################################################

fn main() {
    let mut placeholder = String::new();
    let mut io = StdIo::new(&mut placeholder);

    let n: usize = io.next();
    let s = io.next_bytes(); // Vec<u8>

    let mut il = n;
    let mut f = (false, false, false);
    for (i, &b) in s.iter().enumerate() {
        if b == b'A' {
            f.0 = true;
        }
        if b == b'B' {
            f.1 = true;
        }
        if b == b'C' {
            f.2 = true;
        }
        if f.0 && f.1 && f.2 {
            il = i + 1;
            break;
        }
    }
    let mut ir = 0;
    let mut f = (false, false, false);
    for (i, &b) in s.iter().enumerate().rev() {
        if b == b'A' {
            f.0 = true;
        }
        if b == b'B' {
            f.1 = true;
        }
        if b == b'C' {
            f.2 = true;
        }
        if f.0 && f.1 && f.2 {
            ir = i;
            break;
        }
    }
    debug!(il, ir);

    let mut ans = 0;
    let mut cnt = (0, 0, 0);
    let mut i = il;
    let mut j = il;
    let mut pil = il;
    loop {
        let f0 = cnt.0 > 0 && cnt.1 > 0 && cnt.2 > 0;

        if f0 {
            debug!(cnt, i, j);
            if s[i] == b'A' {
                cnt.0 -= 1;
            }
            if s[i] == b'B' {
                cnt.1 -= 1;
            }
            if s[i] == b'C' {
                cnt.2 -= 1;
            }
            i += 1;

            let f1 = cnt.0 > 0 && cnt.1 > 0 && cnt.2 > 0;
            if f1 {
                continue;
            }
            else {
                debug!();
                debug!(cnt, i, j, pil);
                let i0 = i - pil;
                let i1 = 1 + ir - j;
                debug!(i0, i1);
                let a = i0 * i1;
                debug!(a);
                ans += a;
                pil = i;
            }
        }
        else {
            if j < ir {
                if s[j] == b'A' {
                    cnt.0 += 1;
                }
                if s[j] == b'B' {
                    cnt.1 += 1;
                }
                if s[j] == b'C' {
                    cnt.2 += 1;
                }
                j += 1;
            }
            else {
                break;
            }
        }
    }
    io.put(ans);
    io.putn();
}
