use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use openraft::async_runtime::WatchReceiver;
use tokio::time::timeout;

use super::{Cluster, Command};

pub const LEASE: Duration = Duration::from_secs(5);
pub const LEASE_MARGIN: Duration = Duration::from_secs(2);
const RENEW_WITHIN: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct LeaseBook {
    book: Mutex<Book>,
    capable: Mutex<HashMap<u64, bool>>,
}

#[derive(Default)]
struct Book {
    seen: HashMap<String, Instant>,
    renewed: HashMap<String, u64>,
}

impl LeaseBook {
    pub(super) fn renewed(&self, service: &str, index: u64) {
        let mut book = self.book.lock().unwrap();
        book.seen.insert(service.to_owned(), Instant::now());
        book.renewed.insert(service.to_owned(), index);
    }

    pub(super) fn writer_changed(&self, service: &str) {
        let mut book = self.book.lock().unwrap();
        book.seen.insert(service.to_owned(), Instant::now());
        book.renewed.remove(service);
    }

    pub(super) fn restored(&self) {
        let mut book = self.book.lock().unwrap();
        let now = Instant::now();
        for seen in book.seen.values_mut() {
            *seen = now;
        }
        book.renewed.clear();
    }

    pub(super) fn heard(&self, node: u64, leases: bool) {
        self.capable.lock().unwrap().insert(node, leases);
    }

    fn accepted(&self, service: &str, index: u64) -> bool {
        self.book
            .lock()
            .unwrap()
            .renewed
            .get(service)
            .is_some_and(|renewed| *renewed >= index)
    }

    fn proven(&self, service: &str) -> bool {
        self.book.lock().unwrap().renewed.contains_key(service)
    }

    fn lapsed(&self, service: &str, caught_up: bool) -> bool {
        if !caught_up {
            return false;
        }
        let mut book = self.book.lock().unwrap();
        let seen = *book
            .seen
            .entry(service.to_owned())
            .or_insert_with(Instant::now);
        seen.elapsed() >= LEASE + LEASE_MARGIN
    }

    fn all_capable(&self, me: u64, members: impl Iterator<Item = u64>) -> bool {
        let capable = self.capable.lock().unwrap();
        members
            .into_iter()
            .all(|id| id == me || capable.get(&id) == Some(&true))
    }
}

impl Cluster {
    pub async fn leases_on(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let me = running.identity.node;
        let members: Vec<u64> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .map(|(id, _)| *id)
            .collect();
        self.leases.all_capable(me, members.into_iter())
    }

    pub async fn lease_proven(&self, service: &str) -> bool {
        self.leases_on().await && self.leases.proven(service)
    }

    pub async fn renew_lease(&self, service: &str) -> bool {
        let Some(me) = self.me().await else {
            return false;
        };
        let command = Command::Lease {
            service: service.to_owned(),
            server: me,
        };
        match timeout(RENEW_WITHIN, self.write_once(command)).await {
            Ok(Ok(Some(index))) => self.leases.accepted(service, index),
            _ => false,
        }
    }

    pub async fn lease_lapsed(&self, service: &str) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let metrics = running.raft.metrics().borrow_watched().clone();
        let caught_up = metrics
            .last_applied
            .is_some_and(|applied| applied.committed_leader_id().term == metrics.current_term);
        self.leases.lapsed(service, caught_up)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renewal_counts_only_for_its_own_writer_term() {
        let book = LeaseBook::default();
        assert!(!book.proven("main"));
        book.renewed("main", 10);
        assert!(book.proven("main"));
        assert!(book.accepted("main", 10));
        assert!(!book.accepted("main", 11));
        book.writer_changed("main");
        assert!(!book.proven("main"));
        assert!(!book.accepted("main", 10));
    }

    #[test]
    fn a_lease_lapses_only_once_the_leader_has_applied_its_term() {
        let book = LeaseBook::default();
        book.book
            .lock()
            .unwrap()
            .seen
            .insert("main".into(), Instant::now() - LEASE - LEASE_MARGIN);
        assert!(!book.lapsed("main", false));
        assert!(book.lapsed("main", true));
        assert!(!book.lapsed("other", true));
        book.restored();
        assert!(!book.lapsed("main", true));
    }

    #[test]
    fn leases_need_every_member_to_know_them() {
        let book = LeaseBook::default();
        book.heard(2, true);
        assert!(!book.all_capable(1, [1, 2, 3].into_iter()));
        book.heard(3, false);
        assert!(!book.all_capable(1, [1, 2, 3].into_iter()));
        book.heard(3, true);
        assert!(book.all_capable(1, [1, 2, 3].into_iter()));
    }
}
