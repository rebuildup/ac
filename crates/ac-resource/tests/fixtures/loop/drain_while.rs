use std::collections::VecDeque;

fn drain_vec(mut v: Vec<i64>) -> i64 {
    let mut s = 0i64;
    while let Some(x) = v.pop() {
        s += x;
    }
    s
}

fn drain_deque(mut q: VecDeque<i64>) -> i64 {
    let mut s = 0i64;
    while let Some(x) = q.pop_front() {
        s += x;
        if x > 0 {
            q.push_back(x - 1);
        }
    }
    s
}

fn main() {
    let _ = drain_vec(vec![1, 2, 3]);
    let mut q = VecDeque::new();
    q.push_back(3);
    let _ = drain_deque(q);
}
