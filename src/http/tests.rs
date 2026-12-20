use super::*;

#[test]
fn form_encoding() {
    assert_eq!(encode("a b&c=d"), "a%20b%26c%3Dd");
    assert_eq!(encode("rust (1.85)"), "rust%20%281.85%29");
}

/// Reader that yields one byte per `delay` — under every
/// per-operation timeout but over any total deadline.
struct Trickle {
    remaining: usize,
    delay: Duration,
}

impl std::io::Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        std::thread::sleep(self.delay);
        buf[0] = b'x';
        self.remaining -= 1;
        Ok(1)
    }
}

#[test]
fn body_read_completes_under_deadline() {
    let reader = Trickle {
        remaining: 4,
        delay: Duration::from_millis(1),
    };
    let body = read_body("http://test/", reader, Duration::from_secs(5)).expect("body");
    assert_eq!(body, b"xxxx");
}

#[test]
fn trickling_body_hits_total_deadline() {
    let reader = Trickle {
        remaining: 10_000,
        delay: Duration::from_millis(5),
    };
    let err = read_body("http://test/", reader, Duration::from_millis(60))
        .expect_err("trickle must be bounded");
    assert!(err.to_string().contains("exceeded"));
}
