use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::http::StatusCode;
use serde::Serialize;

use innos::error::{AppError, Result};

const KEEP: Duration = Duration::from_secs(10 * 60);
const PROGRESS_EVERY: Duration = Duration::from_millis(500);
const SETTLED: &[&str] = &["jobs", "services", "backups", "deploy"];

#[derive(Clone, Serialize)]
pub struct Job {
    pub name: String,
    pub action: &'static str,
    pub step: &'static str,
    pub done: bool,
    pub error: Option<String>,
    pub detail: Option<String>,
    pub progress: Option<Progress>,
    pub started_at: u64,
    #[serde(skip)]
    finished: Option<Instant>,
    #[serde(skip)]
    told: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Default)]
pub struct Jobs(Mutex<HashMap<String, Job>>);

pub struct Running {
    jobs: Arc<Jobs>,
    name: String,
    finished: bool,
}

impl Jobs {
    pub fn start(self: &Arc<Self>, name: &str, action: &'static str) -> Result<Running> {
        let mut jobs = self.0.lock().unwrap();
        if jobs.get(name).is_some_and(|job| !job.done) {
            return Err(AppError::Api(StatusCode::CONFLICT, "busy"));
        }
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        jobs.insert(
            name.to_owned(),
            Job {
                name: name.to_owned(),
                action,
                step: "preparing",
                done: false,
                error: None,
                detail: None,
                progress: None,
                started_at,
                finished: None,
                told: None,
            },
        );
        drop(jobs);
        innos::changes::emit(SETTLED);
        Ok(Running {
            jobs: self.clone(),
            name: name.to_owned(),
            finished: false,
        })
    }

    pub fn list(&self) -> Vec<Job> {
        let mut jobs = self.0.lock().unwrap();
        jobs.retain(|_, job| job.finished.is_none_or(|at| at.elapsed() < KEEP));
        let mut list: Vec<_> = jobs.values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    fn update(&self, name: &str, change: impl FnOnce(&mut Job)) {
        if let Some(job) = self.0.lock().unwrap().get_mut(name) {
            change(job);
        }
    }
}

impl Running {
    pub fn step(&self, step: &'static str) {
        self.jobs.update(&self.name, |job| {
            job.step = step;
            job.progress = None;
        });
        innos::changes::emit(&["jobs"]);
    }

    pub fn progress(&self, progress: Progress) {
        let mut tell = false;
        self.jobs.update(&self.name, |job| {
            job.progress = Some(progress);
            tell = job.told.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
            if tell {
                job.told = Some(Instant::now());
            }
        });
        if tell {
            innos::changes::emit(&["jobs"]);
        }
    }

    pub fn finish(mut self, result: &Result<()>) {
        self.finished = true;
        let (error, detail) = match result {
            Ok(()) => (None, None),
            Err(AppError::Api(_, code)) => (Some((*code).to_owned()), None),
            Err(AppError::Failed { code, detail, shown, .. }) => {
                (Some((*code).to_owned()), shown.then(|| detail.clone()))
            }
            Err(_) => (Some("server_error".into()), None),
        };
        self.jobs.update(&self.name, |job| {
            job.done = true;
            job.error = error;
            job.detail = detail;
            job.finished = Some(Instant::now());
        });
        innos::changes::emit(SETTLED);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.finished {
            self.jobs.update(&self.name, |job| {
                job.done = true;
                job.error = Some("server_error".into());
                job.finished = Some(Instant::now());
            });
            innos::changes::emit(SETTLED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_job_per_service_and_results_are_kept() {
        let jobs = Arc::new(Jobs::default());
        let job = jobs.start("web", "install").unwrap();
        assert!(matches!(
            jobs.start("web", "remove"),
            Err(AppError::Api(StatusCode::CONFLICT, "busy"))
        ));
        let other = jobs.start("db", "update").unwrap();
        job.step("downloading");
        assert_eq!(jobs.list()[1].step, "downloading");
        job.finish(&Err(crate::failed::compose("pull failed".into())));
        drop(other);
        let list = jobs.list();
        assert_eq!(
            (list[1].done, list[1].error.as_deref()),
            (true, Some("compose_failed"))
        );
        assert_eq!(list[1].detail.as_deref(), Some("pull failed"));
        assert_eq!(list[0].error.as_deref(), Some("server_error"));
        assert!(jobs.start("web", "remove").is_ok());
    }
}
