use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::http::StatusCode;

use crate::error::{AppError, Result};

const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_KEYS: usize = 10_000;

#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, (Instant, u32)>>);

impl Limiter {
    pub fn check(&self, key: String, limit: u32) -> Result<()> {
        self.check_at(key, limit, Instant::now())
    }

    pub fn peek(&self, key: &str, limit: u32) -> Result<()> {
        let seen = self.0.lock().unwrap();
        match seen.get(key) {
            Some((start, count)) if *count >= limit && start.elapsed() < WINDOW => {
                Err(AppError::Api(StatusCode::TOO_MANY_REQUESTS, "rate_limited"))
            }
            _ => Ok(()),
        }
    }

    fn check_at(&self, key: String, limit: u32, now: Instant) -> Result<()> {
        let mut seen = self.0.lock().unwrap();
        let live = |start: Instant| now.duration_since(start) < WINDOW;
        if seen.len() >= MAX_KEYS {
            seen.retain(|_, (start, _)| live(*start));
        }
        let full = seen.len() >= MAX_KEYS && !seen.contains_key(&key);
        let entry = seen.entry(key).or_insert((now, 0));
        if !live(entry.0) {
            *entry = (now, 0);
        }
        entry.1 += 1;
        if full || entry.1 > limit {
            return Err(AppError::Api(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_each_key_and_resets_after_the_window() {
        let limiter = Limiter::default();
        let now = Instant::now();
        for _ in 0..2 {
            limiter.check_at("a".into(), 2, now).unwrap();
        }
        assert!(limiter.check_at("a".into(), 2, now).is_err());
        assert!(limiter.check_at("b".into(), 2, now).is_ok());
        assert!(limiter.check_at("a".into(), 2, now + WINDOW).is_ok());
    }
}
