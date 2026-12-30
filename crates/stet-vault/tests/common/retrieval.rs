//! Pure-SQL encrypted v7 fixture helper for testing real `v7 -> v8` migrations without retaining
//! the retired legacy `store::Vault` runtime.

#![allow(dead_code)]

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::json;
use stet_vault::store::{open_v7_fixture_conn, Key};

pub const KEY_BYTES: [u8; 32] = [0x9c; 32];
pub const HUMAN: [u8; 32] = [0x11; 32];
pub const BOT: [u8; 32] = [0x21; 32];

pub fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

pub struct V7Fixture {
    pub conn: Connection,
    seq: u8,
}

impl V7Fixture {
    pub fn open_with_key(path: &Path, k: Key) -> Self {
        let conn = open_v7_fixture_conn(path, k).expect("open v7 fixture");
        Self { conn, seq: 0 }
    }

    pub fn open(path: &Path) -> Self {
        let f = Self::open_with_key(path, key());
        f.insert_actor(&HUMAN, "human", "human", None, 1);
        f.insert_actor(&BOT, "bot", "bot", Some(&HUMAN), 2);
        f
    }

    pub fn insert_actor(
        &self,
        pubkey: &[u8; 32],
        kind: &str,
        label: &str,
        parent: Option<&[u8; 32]>,
        created_at: i64,
    ) {
        self.conn
            .execute(
                "INSERT INTO actors(pubkey, kind, label, parent_pubkey, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    pubkey.as_slice(),
                    kind,
                    label,
                    parent.map(|p| p.as_slice()),
                    created_at
                ],
            )
            .expect("insert v7 actor");
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_post(
        &self,
        post_id: &str,
        parent_post_id: Option<&str>,
        author: &[u8; 32],
        board: &str,
        visibility: &str,
        vault_only: bool,
        role: &str,
        created_at: i64,
    ) {
        self.conn
            .execute(
                "INSERT INTO posts(post_id, parent_post_id, author_pubkey, board, visibility, \
                                   vault_only, created_at, role) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    post_id,
                    parent_post_id,
                    author.as_slice(),
                    board,
                    visibility,
                    if vault_only { 1i64 } else { 0i64 },
                    created_at,
                    role
                ],
            )
            .expect("insert v7 post");
    }

    pub fn append_change(
        &mut self,
        post_id: &str,
        author: &[u8; 32],
        change_hash: Option<[u8; 32]>,
        heads: &[String],
        created_at: i64,
        nodes: &[(&str, i64, &str, &str)],
    ) -> i64 {
        self.seq = self.seq.wrapping_add(1);
        let hash = change_hash.unwrap_or([self.seq; 32]);
        let heads_json = serde_json::to_string(heads).unwrap();
        let bytes = format!("change {post_id} {}", self.seq).into_bytes();
        self.conn
            .execute(
                "INSERT INTO post_changes(post_id, author_pubkey, change_hash, heads_json, \
                                          change_bytes, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    post_id,
                    author.as_slice(),
                    hash.as_slice(),
                    heads_json,
                    bytes,
                    created_at
                ],
            )
            .expect("insert v7 post_change");
        let tx_id = self.conn.last_insert_rowid();
        self.conn
            .execute(
                "DELETE FROM post_nodes WHERE post_id = ?1",
                params![post_id],
            )
            .expect("clear old post_nodes");
        self.conn
            .execute(
                "DELETE FROM post_nodes_fts WHERE post_id = ?1",
                params![post_id],
            )
            .expect("clear old post_nodes_fts");
        for (node_id, ordinal, kind, text) in nodes {
            self.conn
                .execute(
                    "INSERT INTO post_nodes(post_id, node_id, ordinal, kind, text, \
                                            attribution_json, tx_id) \
                     VALUES (?1, ?2, ?3, ?4, ?5, '[]', ?6)",
                    params![post_id, node_id, ordinal, kind, text, tx_id],
                )
                .expect("insert v7 post_node");
            self.conn
                .execute(
                    "INSERT INTO post_nodes_fts(post_id, node_id, kind, text) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![post_id, node_id, kind, text],
                )
                .expect("insert v7 post_nodes_fts");
        }
        tx_id
    }

    pub fn post(&mut self, post_id: &str, text: &str) -> i64 {
        self.insert_post(post_id, None, &HUMAN, "stet", "canon", false, "post", 10);
        let parts: Vec<String> = text
            .split("\n\n")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let ids: Vec<String> = (0..parts.len()).map(|i| format!("n_{i}")).collect();
        let nodes: Vec<(&str, i64, &str, &str)> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| (ids[i].as_str(), i as i64, "paragraph", p.as_str()))
            .collect();
        let heads = vec!["head".to_owned()];
        self.append_change(post_id, &HUMAN, None, &heads, 30, &nodes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_edge(
        &self,
        edge_id: &str,
        source: &str,
        target: &str,
        edge_type: &str,
        author: &[u8; 32],
        status: &str,
        data_json: &str,
        created_at: i64,
    ) {
        self.conn
            .execute(
                "INSERT INTO post_edges(edge_id, source_post_id, target_post_id, edge_type, \
                                        author_pubkey, rationale, status, created_at, data_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    edge_id,
                    source,
                    target,
                    edge_type,
                    author.as_slice(),
                    format!("why {edge_id}"),
                    status,
                    created_at,
                    data_json
                ],
            )
            .expect("insert v7 edge");
    }

    pub fn insert_burst(
        &self,
        post_id: &str,
        node_id: &str,
        tx_first: i64,
        tx_last: i64,
        snapshot_json: &str,
    ) -> i64 {
        self.conn
            .execute(
                "INSERT INTO bursts(post_id, node_id, tx_first, tx_last, t_start_hw_us, \
                                    t_end_hw_us, close_reason, high_friction, snapshot_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 1000000, 2000000, 'pause', 1, ?5, 500)",
                params![post_id, node_id, tx_first, tx_last, snapshot_json],
            )
            .expect("insert v7 burst");
        self.conn.last_insert_rowid()
    }

    pub fn close(self) {
        let _ = self.conn.close();
    }

    pub fn minimal_taste_snapshot_json() -> String {
        json!({
            "schema": "stet.taste.profile.v1",
            "algorithm_version": "1",
            "scope": "global",
            "scope_ref": "",
            "corpus_watermark": "wm-test-1",
            "documents_analyzed": 1,
            "total_words": 8,
            "positive_diction": [],
            "style_metrics": {
                "mean_sentence_words": 4.0,
                "median_sentence_words": 4.0,
                "mean_paragraph_words": 4.0,
                "punctuation_per_100_words": {}
            },
            "pinned_rules": [],
            "evidence_summary": {
                "diction_positive": 1,
                "style_positive": 0,
                "revision_positive": 0,
                "rejection_negative": 0,
                "acceptance_positive": 0
            }
        })
        .to_string()
    }
}
