use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use openraft::async_runtime::WatchReceiver;

use super::{Cluster, Health, Role, View};

struct Node {
    dir: PathBuf,
    cluster: Arc<Cluster>,
}

impl Node {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = PathBuf::from("/tmp").join(format!("innos-live-{}", &id[..12]));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("edition"), "pro").unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let cluster = Cluster::new(
            &dir,
            ([127, 0, 0, 1], port).into(),
            Some(format!("127.0.0.1:{port}")),
        );
        Self { dir, cluster }
    }

    async fn view(&self) -> View {
        self.cluster.view().await.unwrap().expect("in a cluster")
    }

    async fn id(&self) -> String {
        self.cluster.me().await.unwrap().to_string()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn cluster_of(count: usize) -> Vec<Node> {
    let nodes: Vec<Node> = (0..count).map(|_| Node::new()).collect();
    nodes[0].cluster.create("Docky").await.unwrap();
    let token = nodes[0].cluster.token().await.unwrap();
    for node in &nodes[1..] {
        node.cluster.join(&token).await.unwrap();
    }
    let voters = super::voter_target(count);
    eventually("everyone is up and voting", || async {
        let servers = nodes[0].view().await.servers;
        servers.len() == count
            && servers.iter().all(|s| s.health == Health::Up)
            && servers.iter().filter(|s| s.role == Role::Voter).count() == voters
    })
    .await;
    nodes
}

fn role(view: &View, id: &str) -> Option<Role> {
    view.servers.iter().find(|s| s.id == id).map(|s| s.role)
}

async fn ids(nodes: &[Node]) -> Vec<String> {
    let mut ids = Vec::new();
    for node in nodes {
        ids.push(node.id().await);
    }
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_voter_is_swapped_for_a_healthy_learner_and_keeps_its_place() {
    let nodes = cluster_of(4).await;
    let ids = ids(&nodes).await;
    let view = nodes[0].view().await;
    let leader = (0..4)
        .find(|i| view.servers.iter().any(|s| s.leader && s.id == ids[*i]))
        .unwrap();
    let gone = (0..4)
        .find(|i| *i != leader && role(&view, &ids[*i]) == Some(Role::Voter))
        .unwrap();
    let learner = (0..4)
        .find(|i| role(&view, &ids[*i]) == Some(Role::Learner))
        .unwrap();
    nodes[gone].cluster.stop().await;
    eventually("the learner takes the lost voter's place", || async {
        let view = nodes[leader].view().await;
        role(&view, &ids[learner]) == Some(Role::Voter)
            && role(&view, &ids[gone]) == Some(Role::Learner)
            && view
                .servers
                .iter()
                .filter(|s| s.role == Role::Voter)
                .count()
                == 3
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_two_of_five_voters_shrinks_to_three_live_voters() {
    let nodes = cluster_of(5).await;
    let ids = ids(&nodes).await;
    let view = nodes[0].view().await;
    let leader = (0..5)
        .find(|i| view.servers.iter().any(|s| s.leader && s.id == ids[*i]))
        .unwrap();
    let stopped: Vec<usize> = (0..5).filter(|i| *i != leader).take(2).collect();
    for i in &stopped {
        nodes[*i].cluster.stop().await;
    }
    eventually("only the live servers vote", || async {
        let view = nodes[leader].view().await;
        let voters: Vec<_> = view
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter)
            .collect();
        voters.len() == 3
            && voters
                .iter()
                .all(|s| stopped.iter().all(|i| ids[*i] != s.id))
    })
    .await;
    assert_eq!(
        nodes[leader].view().await.servers.len(),
        5,
        "lost servers stay as learners"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn going_from_three_servers_to_two_leaves_one_voter() {
    let nodes = cluster_of(3).await;
    let view = nodes[0].view().await;
    let gone = view.servers.iter().find(|s| !s.leader).unwrap().id.clone();
    let leader = view.servers.iter().find(|s| s.leader).unwrap().id.clone();
    let ids = ids(&nodes).await;
    let at = ids.iter().position(|id| *id == leader).unwrap();
    nodes[at].cluster.remove(gone.parse().unwrap()).await.unwrap();
    eventually("one server votes", || async {
        let servers = nodes[at].view().await.servers;
        servers.len() == 2 && servers.iter().filter(|s| s.role == Role::Voter).count() == 1
    })
    .await;
}

async fn a_change_is_refused_when_only_one_of_three_is_left(leads: bool) {
    let nodes = cluster_of(3).await;
    let ids = ids(&nodes).await;
    let view = nodes[0].view().await;
    let left = (0..3)
        .find(|i| view.servers.iter().any(|s| s.leader == leads && s.id == ids[*i]))
        .unwrap();
    for i in (0..3).filter(|i| *i != left) {
        nodes[i].cluster.stop().await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let refused = tokio::time::timeout(Duration::from_secs(20), nodes[left].cluster.rename("Docky 2"))
        .await
        .expect("an answer instead of waiting for the others");
    assert!(refused.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_that_lost_its_majority_refuses_changes() {
    a_change_is_refused_when_only_one_of_three_is_left(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_follower_that_lost_its_majority_refuses_changes() {
    a_change_is_refused_when_only_one_of_three_is_left(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_whose_raft_stops_on_its_own_comes_back() {
    let node = Node::new();
    node.cluster.create("Docky").await.unwrap();
    node.cluster.resume().await;
    let raft = node.cluster.raft().await.unwrap();
    raft.shutdown().await.unwrap();
    eventually("the cluster restarts and leads again", || async {
        match node.cluster.raft().await {
            Some(now) => now.metrics().borrow_watched().state == openraft::ServerState::Leader,
            None => false,
        }
    })
    .await;
    node.cluster.rename("Docky 2").await.unwrap();
    assert_eq!(node.view().await.name, "Docky 2");
}
