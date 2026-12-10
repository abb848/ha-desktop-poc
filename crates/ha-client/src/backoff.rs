use std::time::Duration;

/// Exponential backoff: 1, 2, 4, ... up to 60 s, with +/-20 % jitter.
pub struct Backoff {
    attempt: u32,
}

const MAX: Duration = Duration::from_secs(60);

impl Backoff {
    pub fn new() -> Self {
        Self { attempt: 0 }
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn next_delay(&mut self) -> Duration {
        let base = Duration::from_secs(1u64 << self.attempt.min(6)).min(MAX);
        self.attempt = self.attempt.saturating_add(1);
        let mut b = [0u8; 2];
        let _ = getrandom::fill(&mut b);
        let r = u16::from_le_bytes(b) as f64 / u16::MAX as f64; // 0..1
        base.mul_f64(0.8 + 0.4 * r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_and_caps() {
        let mut b = Backoff::new();
        let d: Vec<f64> = (0..9).map(|_| b.next_delay().as_secs_f64()).collect();
        for (i, expected) in [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0, 60.0, 60.0].iter().enumerate() {
            assert!(d[i] >= expected * 0.79 && d[i] <= expected * 1.21, "{i}: {}", d[i]);
        }
        b.reset();
        assert!(b.next_delay() <= Duration::from_millis(1210));
    }
}
