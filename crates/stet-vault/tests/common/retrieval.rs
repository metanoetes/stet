//! Fixture helpers for the retrieval tests (search / walk / buildContext): a vault with the two
//! local actors and quick ways to seed posts with paragraph nodes and Arrows.

#![allow(dead_code)]

use std::path::Path;

use stet_vault::store::*;

pub const KEY_BYTES: [u8; 32] = [0x9c; 32];
pub const HUMAN: [u8; 32] = [0x11; 32];
pub const BOT: [u8; 32] = [0x21; 32];

pub fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

pub struct Fixture {
    pub vault: Vault,
    seq: u8,
}

impl Fixture {
    /// An in-memory vault with the human and bot actors already present.
    pub fn in_memory() -> Self {
        let vault = Vault::open_in_memory(key()).unwrap();
        Self::seeded(vault)
    }

    /// A file-backed vault (for migration and raw-connection fixtures).
    pub fn open(path: &Path) -> Self {
        let vault = Vault::open(path, key()).unwrap();
        Self::seeded(vault)
    }

    /// Wrap a vault this test opened itself (actors must already exist).
    pub fn seeded(vault: Vault) -> Self {
        if vault.get_actor(&HUMAN).unwrap().is_none() {
            vault
                .create_actor(NewActor {
                    pubkey: HUMAN,
                    kind: ActorKind::Human,
                    label: "human".into(),
                    parent_pubkey: None,
                    created_at: 1,
                })
                .unwrap();
        }
        if vault.get_actor(&BOT).unwrap().is_none() {
            vault
                .create_actor(NewActor {
                    pubkey: BOT,
                    kind: ActorKind::Bot,
                    label: "bot".into(),
                    parent_pubkey: Some(HUMAN),
                    created_at: 2,
                })
                .unwrap();
        }
        Fixture { vault, seq: 0 }
    }

    /// A `NodeInput` with the host's node-id shape.
    pub fn node(node_id: &str, ordinal: i64, kind: NodeKind, text: &str) -> NodeInput {
        NodeInput {
            node_id: node_id.into(),
            ordinal,
            kind,
            text: text.into(),
            attribution_json: "[]".into(),
        }
    }

    /// Paragraph nodes split on blank lines, like the host's `createPost` projection.
    pub fn paragraphs(text: &str) -> Vec<NodeInput> {
        text.split("\n\n")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .enumerate()
            .map(|(index, part)| {
                Fixture::node(
                    &format!("n_{index}"),
                    index as i64,
                    NodeKind::Paragraph,
                    part,
                )
            })
            .collect()
    }

    fn next_hash(&mut self) -> [u8; 32] {
        self.seq = self.seq.wrapping_add(1);
        [self.seq; 32]
    }

    /// Create a root post on board `stet` and write `nodes` as its first change.
    pub fn post_with_nodes(&mut self, post_id: &str, nodes: Vec<NodeInput>) -> i64 {
        self.vault.create_post(Fixture::new_post(post_id)).unwrap();
        self.append(post_id, None, nodes)
    }

    /// Create a root post whose nodes are the blank-line paragraphs of `text`.
    pub fn post(&mut self, post_id: &str, text: &str) -> i64 {
        self.post_with_nodes(post_id, Fixture::paragraphs(text))
    }

    /// A root, canon, non-private `NewPost`.
    pub fn new_post(post_id: &str) -> NewPost {
        NewPost {
            post_id: post_id.into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "stet".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 10,
        }
    }

    /// A `NewPost` with a parent and/or `vault_only`.
    pub fn new_post_with(post_id: &str, parent: Option<&str>, vault_only: bool) -> NewPost {
        let mut post = Fixture::new_post(post_id);
        post.parent_post_id = parent.map(str::to_string);
        post.vault_only = vault_only;
        post
    }

    /// Append a human change replacing the projection (`base_tx_id` is looked up).
    pub fn append(&mut self, post_id: &str, base_tx_id: Option<i64>, nodes: Vec<NodeInput>) -> i64 {
        let change = NewChange {
            post_id: post_id.into(),
            author_pubkey: HUMAN,
            change_hash: self.next_hash(),
            heads: vec!["head".into()],
            change_bytes: format!("change {post_id} {}", self.seq).into_bytes(),
            created_at: 30,
            base_tx_id,
            nodes: Some(nodes),
        };
        self.vault.append_change(change).unwrap().tx_id().unwrap()
    }

    /// Replace a post's projection through a second human change.
    pub fn edit(&mut self, post_id: &str, nodes: Vec<NodeInput>) -> i64 {
        let base = self
            .vault
            .list_changes(post_id, None)
            .unwrap()
            .last()
            .map(|change| change.tx_id);
        self.append(post_id, base, nodes)
    }

    /// A `NewEdge` with the given author and requested status.
    pub fn new_edge(
        edge_id: &str,
        edge_type: &str,
        source: &str,
        target: &str,
        author: [u8; 32],
        status: Option<EdgeStatus>,
    ) -> NewEdge {
        NewEdge {
            edge_id: edge_id.into(),
            source_post_id: source.into(),
            target_post_id: target.into(),
            edge_type: edge_type.into(),
            author_pubkey: author,
            rationale: format!("why {edge_id}"),
            status,
            anchor_node_id: None,
            data_json: "{}".into(),
            created_at: 20,
        }
    }

    /// A human-authored Arrow; `None` status is canon.
    pub fn edge(&self, edge_id: &str, edge_type: &str, source: &str, target: &str) {
        self.vault
            .create_edge(Fixture::new_edge(
                edge_id, edge_type, source, target, HUMAN, None,
            ))
            .unwrap();
    }

    /// A human-authored Arrow with an explicit status (for pruned rows).
    pub fn edge_status(
        &self,
        edge_id: &str,
        edge_type: &str,
        source: &str,
        target: &str,
        status: EdgeStatus,
    ) {
        self.vault
            .create_edge(Fixture::new_edge(
                edge_id,
                edge_type,
                source,
                target,
                HUMAN,
                Some(status),
            ))
            .unwrap();
    }

    /// A bot-authored Arrow, always `proposed`.
    pub fn bot_edge(&self, edge_id: &str, edge_type: &str, source: &str, target: &str) {
        self.vault
            .create_edge(Fixture::new_edge(
                edge_id, edge_type, source, target, BOT, None,
            ))
            .unwrap();
    }
}

/// `post#node` of every hit, in result order.
pub fn hit_ids(result: &search::SearchResult) -> Vec<String> {
    result
        .hits
        .iter()
        .map(|hit| format!("{}#{}", hit.post_id, hit.node_id))
        .collect()
}

/// `post_id` of every walked node, in result order.
pub fn node_ids(result: &walk::WalkResult) -> Vec<String> {
    result
        .nodes
        .iter()
        .map(|node| node.post.post_id.clone())
        .collect()
}
