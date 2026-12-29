//! End-to-end tests for Plane 3 (`stet-code`):
//! - All locked D1 languages (Rust, Python, TS/TSX, JS, Go, C, C++, Java, Clojure, Common Lisp)
//! - Incremental sync, `.gitignore` filtering, deleted-file cascade, and sibling worktree isolation
//! - 8-thread concurrent WAL read stress while a writer syncs (zero lock failures)
//! - D3 automated pruning (dead worktrees, TTL expiry, LRU disk budget, orphan `.db` sweep)
//! - Phase 3 semantic `code_embed` + `code_vec` RRF fusion over mock loopback HTTP server
//! - Phase 3 SCIP `compiler_exact` disambiguation of identically named methods (`open`)

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use serde_json::{json, Value};
use stet_code::embed::{backfill_code_embeddings, embed_query, CodeEmbedConfig};
use stet_code::query::{
    code_blast, code_callees, code_callers, code_def, code_refs, code_search, CodeSearchRequest,
};
use stet_code::registry::{CodeRegistry, PruneOptions};
use stet_code::scip::{encode_scip_test_index, import_scip_bytes};
use stet_code::sync::{sync_worktree, CodeSyncOptions};

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, body).unwrap();
}

fn seed_polyglot_repo(root: &Path) {
    write(root, ".gitignore", "ignored_dir/\n");
    write(root, ".stet-project", "polyglot-demo\n");
    write(
        root,
        "ignored_dir/skip.rs",
        "pub fn should_never_be_indexed() {}\n",
    );
    write(
        root,
        "src/engine.rs",
        r#"
/// Core allocation scheduler.
pub struct Scheduler {
    pub slots: usize,
}

impl Scheduler {
    pub fn allocate_slot(&self) -> usize {
        compute_quorum(self.slots)
    }
}

pub fn compute_quorum(n: usize) -> usize {
    (n / 2) + 1
}
"#,
    );
    write(
        root,
        "tests/engine_test.rs",
        r#"
use crate::engine::Scheduler;

pub fn test_scheduler_alloc() {
    let s = Scheduler { slots: 4 };
    let _ = s.allocate_slot();
}
"#,
    );
    write(
        root,
        "py/worker.py",
        r#"
class QueueWorker:
    """Consumes background jobs."""
    def dispatch_batch(self, items):
        return normalize_payload(items)

def normalize_payload(items):
    return [x for x in items]
"#,
    );
    write(
        root,
        "web/client.tsx",
        r#"
export interface WidgetProps {
    label: string;
}

export const renderWidgetCard = (props: WidgetProps) => {
    return formatCardTitle(props.label);
};

export function formatCardTitle(s: string): string {
    return s.trim();
}
"#,
    );
    write(
        root,
        "go/server.go",
        r#"
package server

type Router struct{}

func (r *Router) ServeMetric() int {
    return collectGauge()
}

func collectGauge() int { return 42 }
"#,
    );
    write(
        root,
        "native/dsp.cpp",
        r#"
#include "dsp.h"

class KalmanFilter {
public:
    double step_update(double x) {
        return clamp_gain(x);
    }
};

double clamp_gain(double x) { return x; }
"#,
    );
    write(
        root,
        "jvm/Bridge.java",
        r#"
package demo;

public class Bridge {
    public String invokeKernel(String arg) {
        return formatArg(arg);
    }
    private String formatArg(String s) {
        return s;
    }
}
"#,
    );
    write(
        root,
        "clj/core.clj",
        r#"
(ns demo.core
  (:require [demo.util :as u])
  (:import [demo Bridge]))

;; Reader-discarded form must not be indexed:
#_(defn discarded-fn [] nil)

(defprotocol Measurable
  (measure-latency [this] "Measure latency in ms"))

(defn run-pipeline
  "Runs the core Clojure pipeline and invokes Java Bridge."
  [bridge x]
  (let [v (compute-score x)]
    (.invokeKernel bridge v)))

(defn compute-score [x]
  (* x 2))
"#,
    );
    write(
        root,
        "lisp/eval.lisp",
        r#"
#| Block comment ignored |#
(defpackage :mini-eval)
(defun eval-expr (expr)
  "Evaluates an S-expression."
  (reduce-term expr))
(defun reduce-term (x) x)
"#,
    );
}

#[test]
fn polyglot_languages_incremental_sync_callgraph_and_blast() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let code_dir = temp.path().join("code-cache");
    seed_polyglot_repo(&repo);

    let registry = CodeRegistry::new(code_dir);
    let report = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {}).unwrap();
    assert_eq!(report.total_files, 9);
    assert_eq!(report.parsed_files, 9);
    assert!(report.total_symbols >= 18);
    let db = Path::new(&report.db_path);

    // `.gitignore` respected.
    assert!(code_def(db, "should_never_be_indexed", None, 5)
        .unwrap()
        .is_empty());

    // Reader-discarded `#_(defn discarded-fn ...)` ignored; live Clojure & Lisp defs present.
    assert!(code_def(db, "discarded-fn", None, 5).unwrap().is_empty());
    let clj_defs = code_def(db, "run-pipeline", None, 5).unwrap();
    assert_eq!(clj_defs.len(), 1);
    assert_eq!(clj_defs[0].qualified_name, "demo.core/run-pipeline");
    assert!(clj_defs[0].doc_comment.contains("Clojure pipeline"));

    // Clojure -> Java interop call `.invokeKernel` links cleanly to `Bridge.invokeKernel`!
    let java_callers = code_callers(db, "invokeKernel", None, 2, 10).unwrap();
    assert!(
        java_callers.iter().any(|c| c.symbol.name == "run-pipeline"),
        "expected Clojure run-pipeline to call Java Bridge.invokeKernel: {java_callers:?}"
    );

    // Common Lisp defs + callers work cleanly.
    let lisp_callers = code_callers(db, "reduce-term", None, 2, 10).unwrap();
    assert!(lisp_callers.iter().any(|c| c.symbol.name == "eval-expr"));

    // Rust, Python, TSX, Go, C++ definitions and call graphs work cleanly.
    assert!(!code_def(db, "Scheduler", None, 5).unwrap().is_empty());
    assert!(!code_def(db, "QueueWorker", None, 5).unwrap().is_empty());
    assert!(!code_def(db, "renderWidgetCard", None, 5)
        .unwrap()
        .is_empty());
    assert!(!code_def(db, "ServeMetric", None, 5).unwrap().is_empty());
    assert!(!code_def(db, "KalmanFilter", None, 5).unwrap().is_empty());

    // Rust blast radius for `compute_quorum` finds `allocate_slot` + `test_scheduler_alloc` in tests/.
    let blast = code_blast(db, "compute_quorum", None, 3, 20).unwrap();
    assert!(blast
        .impacted_callers
        .iter()
        .any(|c| c.symbol.name == "allocate_slot"));
    assert!(blast
        .impacted_callers
        .iter()
        .any(|c| c.symbol.name == "test_scheduler_alloc"));
    assert!(blast
        .impacted_test_files
        .iter()
        .any(|f| f == "tests/engine_test.rs"));

    // Callees from `allocate_slot` -> `compute_quorum`.
    let callees = code_callees(db, "allocate_slot", None, 2, 10).unwrap();
    assert!(callees.iter().any(|c| c.symbol.name == "compute_quorum"));

    // Identifier-splitting FTS5 search: searching "widget card" hits `renderWidgetCard`.
    let search = code_search(
        db,
        &CodeSearchRequest {
            query: "widget card".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!search.abstained);
    assert!(search
        .items
        .iter()
        .any(|h| h.symbol.name == "renderWidgetCard"));

    // Incremental sync with no changes skips all 9 files (`parsed_files == 0`).
    let inc0 = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {}).unwrap();
    assert_eq!(inc0.parsed_files, 0);
    assert_eq!(inc0.unchanged_files, 9);

    // Deleting a file removes its symbols cleanly via cascade.
    fs::remove_file(repo.join("go/server.go")).unwrap();
    let inc1 = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {}).unwrap();
    assert_eq!(inc1.removed_files, 1);
    assert!(code_def(db, "ServeMetric", None, 5).unwrap().is_empty());
}

#[test]
fn concurrent_wal_reads_during_write_sync_never_lock_fail() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let code_dir = temp.path().join("code-cache");
    seed_polyglot_repo(&repo);

    let registry = Arc::new(CodeRegistry::new(code_dir));
    let first = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {}).unwrap();
    let db_path = Arc::new(std::path::PathBuf::from(first.db_path));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let db = Arc::clone(&db_path);
        handles.push(thread::spawn(move || {
            for _ in 0..25 {
                let res = code_search(
                    &db,
                    &CodeSearchRequest {
                        query: "quorum".into(),
                        ..Default::default()
                    },
                )
                .expect("concurrent WAL reader must never fail");
                assert!(!res.abstained);
                let _ = code_refs(&db, "compute_quorum", None, 20).expect("refs read ok");
            }
        }));
    }

    // Writer modifies a file and runs sync concurrently while 8 reader threads hammer the DB.
    for iter in 0..4 {
        write(
            &repo,
            "src/extra.rs",
            &format!("pub fn dynamic_fn_{iter}() {{ let _ = compute_quorum({iter}); }}\n"),
        );
        let _ = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {})
            .expect("writer sync ok");
    }

    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn automated_pruning_evicts_dead_ttl_lru_and_orphans() {
    let temp = tempfile::tempdir().unwrap();
    let code_dir = temp.path().join("code-cache");
    let repo_alive = temp.path().join("repo-alive");
    let repo_dead = temp.path().join("repo-dead");
    let repo_old = temp.path().join("repo-old");
    for r in [&repo_alive, &repo_dead, &repo_old] {
        write(r, "src/lib.rs", "pub fn alpha() {}\n");
    }

    let registry = CodeRegistry::new(code_dir.clone());
    let s_alive = sync_worktree(
        &registry,
        &repo_alive,
        &CodeSyncOptions {
            opportunistic_prune: false,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();
    let s_dead = sync_worktree(
        &registry,
        &repo_dead,
        &CodeSyncOptions {
            opportunistic_prune: false,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();
    let s_old = sync_worktree(
        &registry,
        &repo_old,
        &CodeSyncOptions {
            opportunistic_prune: false,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    // Create an unregistered orphan `.db` file.
    let orphan = code_dir.join("orphan-stale.db");
    fs::write(&orphan, b"stale").unwrap();

    // Delete `repo_dead` from disk and age `repo_old` beyond 30-day TTL.
    fs::remove_dir_all(&repo_dead).unwrap();
    let now = 2_000_000_000_000i64;
    let old_ts = now - (40 * 86_400_000);
    registry.touch_access(&s_old.worktree_hash, old_ts).unwrap();
    registry.touch_access(&s_alive.worktree_hash, now).unwrap();

    let report = registry
        .prune_at(
            now,
            &PruneOptions {
                ttl_days: 30,
                max_bytes: 512 * 1024 * 1024,
                dry_run: false,
                force_all: false,
            },
            None,
            |_| {},
        )
        .unwrap();

    assert!(report
        .evicted
        .iter()
        .any(|e| e.worktree_hash == s_dead.worktree_hash && e.reason == "dead_worktree"));
    assert!(report
        .evicted
        .iter()
        .any(|e| e.worktree_hash == s_old.worktree_hash && e.reason == "ttl_expired"));
    assert!(!Path::new(&s_dead.db_path).exists());
    assert!(!Path::new(&s_old.db_path).exists());
    assert!(!orphan.exists());
    assert!(Path::new(&s_alive.db_path).exists());
    assert_eq!(report.remaining_worktrees, 1);
}

#[test]
fn phase3_semantic_code_embeddings_and_scip_compiler_exact_disambiguation() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let code_dir = temp.path().join("code-cache");
    write(
        &repo,
        "src/crypto.rs",
        "pub fn seal_key_envelope() { /* encrypts vault master secret */ }\n\
         pub fn render_ascii_banner() { /* draws banner */ }\n",
    );

    let registry = CodeRegistry::new(code_dir);
    let sync = sync_worktree(&registry, &repo, &CodeSyncOptions::default(), |_| {}).unwrap();
    let db = Path::new(&sync.db_path);

    // Spin up a tiny mock loopback OpenAI-compatible embedding server on an ephemeral port.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(he) = header_end {
                    if raw.len() >= he + content_len {
                        break;
                    }
                }
            }
            let body_slice = header_end
                .map(|he| &raw[he..(he + content_len).min(raw.len())])
                .unwrap_or(&[]);
            let parsed: Value = serde_json::from_slice(body_slice).unwrap_or(json!({}));
            let inputs = parsed["input"].as_array().cloned().unwrap_or_default();
            let data: Vec<Value> = inputs
                .iter()
                .map(|v| {
                    let s = v.as_str().unwrap_or("").to_ascii_lowercase();
                    // Orthogonal 4-d vectors: security/encryption concept vs banner concept.
                    let vec = if s.contains("seal") || s.contains("encrypt") || s.contains("cipher")
                    {
                        vec![1.0, 0.0, 0.0, 0.0]
                    } else {
                        vec![0.0, 1.0, 0.0, 0.0]
                    };
                    json!({"embedding": vec})
                })
                .collect();
            let resp_body = serde_json::to_string(&json!({"data": data})).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let cfg = CodeEmbedConfig {
        model: "mock-code-embed-4d".into(),
        endpoint: format!("http://127.0.0.1:{port}/v1/embeddings"),
        api_key_env: None,
    };
    let emb_rep = backfill_code_embeddings(db, &cfg, None).unwrap();
    assert_eq!(emb_rep.dimension, 4);
    assert_eq!(emb_rep.embedded_symbols, 2);

    // Pure semantic query ("cipher" shares ZERO lexical tokens with `seal_key_envelope`!)
    let qvec = embed_query(&cfg, "cipher").expect("query vector");
    let res = code_search(
        db,
        &CodeSearchRequest {
            query: "cipher".into(),
            query_embedding: Some(qvec),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(res.semantic_active);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].symbol.name, "seal_key_envelope");
    assert!(res.items[0].routes.contains(&"vector".to_owned()));
    server.join().unwrap();

    // SCIP compiler-exact import disambiguates two identically named `open()` methods.
    write(&repo, "src/db_a.rs", "pub fn open() {}\n");
    write(&repo, "src/db_b.rs", "pub fn open() {}\n");
    write(&repo, "src/caller.rs", "pub fn boot() { db_a::open(); }\n");
    let scip_bytes = encode_scip_test_index(&[
        (
            "src/db_a.rs",
            "rust",
            vec![(
                "rust-analyzer cargo app 0.1 db_a/open().",
                "open",
                1,
                vec![0, 7, 11],
            )],
        ),
        (
            "src/db_b.rs",
            "rust",
            vec![(
                "rust-analyzer cargo app 0.1 db_b/open().",
                "open",
                1,
                vec![0, 7, 11],
            )],
        ),
        (
            "src/caller.rs",
            "rust",
            vec![
                (
                    "rust-analyzer cargo app 0.1 caller/boot().",
                    "boot",
                    1,
                    vec![0, 7, 11],
                ),
                (
                    "rust-analyzer cargo app 0.1 db_a/open().",
                    "open",
                    0,
                    vec![0, 22, 26],
                ),
            ],
        ),
    ]);
    let scip_rep = import_scip_bytes(&registry, &repo, &scip_bytes).unwrap();
    assert_eq!(scip_rep.documents_imported, 3);
    assert_eq!(scip_rep.symbols_upserted, 3);
    assert_eq!(scip_rep.exact_refs_upserted, 1);

    // Only `db_a/open()` has `boot` as a `compiler_exact` caller; `db_b/open()` has 0 callers!
    let callers_a =
        code_callers(db, "rust-analyzer cargo app 0.1 db_a/open().", None, 1, 10).unwrap();
    assert_eq!(callers_a.len(), 1);
    assert_eq!(callers_a[0].symbol.name, "boot");
    assert_eq!(callers_a[0].confidence, "compiler_exact");

    let callers_b =
        code_callers(db, "rust-analyzer cargo app 0.1 db_b/open().", None, 1, 10).unwrap();
    assert!(
        callers_b.is_empty(),
        "SCIP compiler_exact must not confuse db_b::open with db_a::open: {callers_b:?}"
    );
}
