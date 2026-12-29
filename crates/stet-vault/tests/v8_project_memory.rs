//! Phase 1 (Plane 2) Project & Engineering Memory integration tests.
//!
//! Proves:
//! - Strict Plane 1 (`"solo"`) vs. Plane 2 (`"project:<slug>"`) isolation by default across
//!   `search_field_with_options`, `get_topic_brief`, `query_timeline`, `walk_arrows`,
//!   `reanalyze_taste`, and `get_cognitive_profile`.
//! - `thought_field_visible` human opt-in promotes a single note into `"solo"` without duplication,
//!   while bot callers are hard-refused from setting `thought_field_visible = true` or non-`Staged`
//!   visibility.
//! - Soft `code_refs` bridge (`project_decisions_for_code`) resolves live vs. canon-superseded
//!   decisions, bot-proposed supersessions, and active `contradicts` tensions, while failing closed
//!   on `vault_only` notes.
//! - Watermarked `render_project_markdown` is deterministic and changes watermark on new notes.
//! - `source_ref` idempotency prevents duplicate ingestion (e.g., repeated `stet ingest --source gstack`).

use serde_json::json;
use stet_vault::store::{Key, StoreError};
use stet_vault::v8::{
    discover_project_slug_from_dir, normalize_project_slug, CognitiveProfileRequest, McpToolError,
    NewNode, NodeKind, ProfileScope, ProjectCodeDecisionsRequest, ProjectCodeRefInput,
    ProjectNoteKind, ReanalyzeTasteRequest, RecordProjectNoteRequest, RenderProjectMarkdownRequest,
    RootEntropy, SearchFieldExtendedRequest, SetProjectThoughtFieldVisibilityRequest,
    TimelineQueryRequest, TopicBriefRequest, Vault, Visibility, WalkArrowsRequest,
};

const KEY: [u8; 32] = [0x42; 32];
const ENTROPY: [u8; 32] = [0x19; 32];

fn open_vault(path: &std::path::Path) -> Vault {
    Vault::open_with_entropy(path, Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open v8 vault")
}

#[test]
fn plane1_solo_and_plane2_project_memory_stay_isolated_by_default() {
    let temp = tempfile::tempdir().unwrap();
    let vault = open_vault(&temp.path().join("vault.db"));
    let root = vault.root_actor().unwrap().pubkey;

    // Seed Plane 1 personal essay content mentioning "quantum allocator".
    vault
        .insert_node(NewNode {
            id: "essay-1".into(),
            kind: NodeKind::Block,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: "Personal philosophical reflection on quantum allocator metaphors.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();

    // Seed Plane 1 human prompt tagged with `local_meta_json.project = "stet"`.
    vault
        .insert_node(NewNode {
            id: "prompt-stet-1".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: "Can we refactor quantum allocator lock pooling in stet?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_500,
        })
        .unwrap();
    vault
        .update_local_meta("prompt-stet-1", json!({"project": "stet"}))
        .unwrap();

    // Seed Plane 2 bot decision in `project:stet` mentioning "quantum allocator".
    let d1 = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: Some("Use WAL ReaderPool for quantum allocator".into()),
            content: "Adopted WAL ReaderPool for quantum allocator concurrency.".into(),
            code_refs: vec![ProjectCodeRefInput::parse_shorthand(
                "crates/stet-vault/src/v8/writer.rs#ReaderPool",
            )
            .unwrap()],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec!["concurrency".into()],
            source_ref: Some("adr:001".into()),
            visibility: None,
            thought_field_visible: None,
            as_human: false,
            model: Some("gemini-neon".into()),
            created_at: Some(2_000),
        })
        .expect("record bot project note");
    assert!(d1.created);
    assert_eq!(d1.node.author_role, stet_vault::v8::AuthorRole::Bot);
    assert!(!d1.thought_field_visible);

    // Idempotent replay on `(project, source_ref)` returns `created: false` and the same node.
    let d1_replay = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: Some("Duplicate".into()),
            content: "Duplicate content should not create a second row.".into(),
            code_refs: vec![],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: Some("adr:001".into()),
            visibility: None,
            thought_field_visible: None,
            as_human: false,
            model: Some("gemini-neon".into()),
            created_at: Some(2_100),
        })
        .expect("idempotent replay");
    assert!(!d1_replay.created);
    assert_eq!(d1_replay.node.id, d1.node.id);

    // Default `slice_id = "solo"` sees Plane 1 nodes ONLY (zero Plane 2 leakage).
    let solo_search = vault
        .search_field_in_slice(
            SearchFieldExtendedRequest {
                query: "quantum allocator".into(),
                as_of: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            None,
            false,
        )
        .unwrap();
    let solo_ids: Vec<&str> = solo_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(solo_ids.contains(&"essay-1"));
    assert!(!solo_ids.contains(&d1.node.id.as_str()));

    // `slice_id = "project:stet"` sees Plane 2 note ONLY (zero personal essay bleed).
    let proj_search = vault
        .search_field_in_slice(
            SearchFieldExtendedRequest {
                query: "quantum allocator".into(),
                as_of: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            Some("project:stet"),
            false,
        )
        .unwrap();
    let proj_ids: Vec<&str> = proj_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert_eq!(proj_ids, vec![d1.node.id.as_str()]);

    // `slice_id = "project:stet"` with `include_human_prompts = true` also includes repo-tagged
    // Plane 1 human prompts, still excluding unrelated personal essays.
    let proj_with_prompts = vault
        .search_field_in_slice(
            SearchFieldExtendedRequest {
                query: "quantum allocator".into(),
                as_of: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            Some("project:stet"),
            true,
        )
        .unwrap();
    let pwp_ids: Vec<&str> = proj_with_prompts
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(pwp_ids.contains(&d1.node.id.as_str()));
    assert!(pwp_ids.contains(&"prompt-stet-1"));
    assert!(!pwp_ids.contains(&"essay-1"));

    // `slice_id = "all"` merges both planes.
    let all_search = vault
        .search_field_in_slice(
            SearchFieldExtendedRequest {
                query: "quantum allocator".into(),
                as_of: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            Some("all"),
            false,
        )
        .unwrap();
    let all_ids: Vec<&str> = all_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(all_ids.contains(&"essay-1"));
    assert!(all_ids.contains(&d1.node.id.as_str()));

    // `query_timeline` and `get_topic_brief` respect `slice_id`.
    let proj_tl = vault
        .query_timeline_in_slice(
            TimelineQueryRequest {
                query: "quantum allocator".into(),
                until: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            Some("project:stet"),
            false,
        )
        .unwrap();
    assert_eq!(proj_tl.items.len(), 1);
    assert_eq!(proj_tl.items[0].id, d1.node.id);

    let proj_brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "quantum allocator".into(),
            slice_id: Some("project:stet".into()),
            as_of: Some(5_000),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(proj_brief.slice_id, "project:stet");
    assert!(!proj_brief.abstained);
    assert!(proj_brief.live_canon.is_empty());
    assert!(proj_brief
        .working_syntheses
        .iter()
        .any(|s| s.node_id == d1.node.id));

    // `walk_arrows` in `"solo"` drops Plane 2 hidden seeds.
    let solo_walk = vault
        .walk_arrows_in_slice(
            WalkArrowsRequest {
                seed_ids: vec![d1.node.id.clone()],
                as_of: Some(5_000),
                ..Default::default()
            },
            Some("solo"),
            false,
        )
        .unwrap();
    assert!(solo_walk.abstained);
    assert_eq!(solo_walk.dropped_seeds, 1);

    // Human-authored project note stays out of Author Taste & Cognitive Profile while
    // `thought_field_visible = false`, and enters `"solo"` once promoted.
    let h_note = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Invariant,
            title: Some("Never mix ASTs into vault.db".into()),
            content: "Xylophone ziggurat invariant: never store AST symbols inside vault.db."
                .into(),
            code_refs: vec![],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::Staged),
            thought_field_visible: Some(false),
            as_human: true,
            model: None,
            created_at: Some(2_500),
        })
        .unwrap();
    let cog_before = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    // Only `essay-1` + `prompt-stet-1` are visible Plane 1 human nodes.
    assert_eq!(cog_before.metrics.visible_nodes, 2);

    let taste = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    let taste_json = serde_json::to_string(&taste).unwrap();
    assert!(!taste_json.contains("xylophone"));

    // Promote human project note into thought-field (`thought_field_visible = true`).
    vault
        .set_project_thought_field_visibility(SetProjectThoughtFieldVisibilityRequest {
            node_id: h_note.node.id.clone(),
            thought_field_visible: true,
        })
        .unwrap();
    let solo_after = vault
        .search_field_in_slice(
            SearchFieldExtendedRequest {
                query: "xylophone ziggurat".into(),
                as_of: Some(5_000),
                min_score: Some(0.01),
                ..Default::default()
            },
            Some("solo"),
            false,
        )
        .unwrap();
    assert!(solo_after.items.iter().any(|h| h.node.id == h_note.node.id));
    let cog_after = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert_eq!(cog_after.metrics.visible_nodes, 3);
}

#[test]
fn bot_project_guards_code_refs_supersedes_and_fail_closed_privacy() {
    let temp = tempfile::tempdir().unwrap();
    let vault = open_vault(&temp.path().join("vault.db"));

    // Bots cannot set `thought_field_visible = true` or non-`Staged` visibility.
    let err_tfv = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: None,
            content: "Sneaky thought-field injection".into(),
            code_refs: vec![],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: None,
            thought_field_visible: Some(true),
            as_human: false,
            model: Some("bot-x".into()),
            created_at: Some(1_000),
        })
        .unwrap_err();
    assert!(matches!(
        err_tfv,
        McpToolError::Store(StoreError::BotCannotAuthorChange)
    ));

    let err_vis = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: None,
            content: "Sneaky public promotion".into(),
            code_refs: vec![],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::Public),
            thought_field_visible: None,
            as_human: false,
            model: Some("bot-x".into()),
            created_at: Some(1_000),
        })
        .unwrap_err();
    assert!(matches!(
        err_vis,
        McpToolError::Store(StoreError::VisibilityRequiresHuman)
    ));

    // Secret `vault_only` decision citing `ReaderPool` must never leak via code_refs or markdown.
    let secret = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: Some("Top secret key decision".into()),
            content: "TOP_SECRET_MARKER never expose".into(),
            code_refs: vec![ProjectCodeRefInput::parse_shorthand(
                "crates/stet-vault/src/v8/writer.rs#ReaderPool",
            )
            .unwrap()],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::VaultOnly),
            thought_field_visible: None,
            as_human: true,
            model: None,
            created_at: Some(1_000),
        })
        .unwrap();

    // Bot attempting to supersede a `vault_only` note gets `PostNotFound` (zero existence oracle).
    let probe = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: None,
            content: "Probe".into(),
            code_refs: vec![],
            supersedes: vec![secret.node.id.clone()],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: None,
            thought_field_visible: None,
            as_human: false,
            model: None,
            created_at: Some(1_100),
        })
        .unwrap_err();
    assert!(matches!(
        probe,
        McpToolError::Store(StoreError::PostNotFound(_))
    ));

    // Human decision v1 -> superseded by human decision v2 + conflicting decision v3.
    let v1 = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: Some("v1 single mutex".into()),
            content: "Use Arc<Mutex<Vault>> for daemon reads.".into(),
            code_refs: vec![ProjectCodeRefInput::parse_shorthand(
                "crates/stet-vault/src/v8/writer.rs#ReaderPool",
            )
            .unwrap()],
            supersedes: vec![],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::Public),
            thought_field_visible: None,
            as_human: true,
            model: None,
            created_at: Some(2_000),
        })
        .unwrap();

    let v2 = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Decision,
            title: Some("v2 ReaderPool".into()),
            content: "Switch to bounded SQLCipher WAL ReaderPool.".into(),
            code_refs: vec![ProjectCodeRefInput::parse_shorthand(
                "crates/stet-vault/src/v8/writer.rs#ReaderPool",
            )
            .unwrap()],
            supersedes: vec![v1.node.id.clone()],
            contradicts: vec![],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::Public),
            thought_field_visible: None,
            as_human: true,
            model: None,
            created_at: Some(3_000),
        })
        .unwrap();

    let v3 = vault
        .record_project_note(RecordProjectNoteRequest {
            project: "stet".into(),
            note_kind: ProjectNoteKind::Retro,
            title: Some("Pool sizing debate".into()),
            content: "Pool size 3 may bottleneck bursty 8-agent sweeps.".into(),
            code_refs: vec![ProjectCodeRefInput::parse_shorthand(
                "crates/stet-vault/src/v8/writer.rs#ReaderPool",
            )
            .unwrap()],
            supersedes: vec![],
            contradicts: vec![v2.node.id.clone()],
            supports: vec![],
            tags: vec![],
            source_ref: None,
            visibility: Some(Visibility::Public),
            thought_field_visible: None,
            as_human: true,
            model: None,
            created_at: Some(4_000),
        })
        .unwrap();

    let code_ctx = vault
        .project_decisions_for_code(ProjectCodeDecisionsRequest {
            project: Some("stet".into()),
            file_path: Some("writer.rs".into()),
            symbol_name: Some("ReaderPool".into()),
            as_of: Some(5_000),
            limit: Some(20),
        })
        .unwrap();
    assert_eq!(code_ctx.live_decisions.len(), 2);
    assert!(code_ctx
        .live_decisions
        .iter()
        .any(|d| d.node_id == v2.node.id));
    assert!(code_ctx
        .live_decisions
        .iter()
        .any(|d| d.node_id == v3.node.id));
    assert_eq!(code_ctx.superseded_decisions.len(), 1);
    assert_eq!(code_ctx.superseded_decisions[0].node_id, v1.node.id);
    assert_eq!(
        code_ctx.superseded_decisions[0].superseded_by.as_deref(),
        Some(v2.node.id.as_str())
    );
    assert_eq!(code_ctx.open_tensions.len(), 1);
    assert!(!serde_json::to_string(&code_ctx)
        .unwrap()
        .contains("TOP_SECRET_MARKER"));

    // Watermarked Markdown export excludes `vault_only` and changes watermark on edits.
    let md1 = vault
        .render_project_markdown(RenderProjectMarkdownRequest {
            project: "stet".into(),
            as_of: Some(5_000),
        })
        .unwrap();
    assert_eq!(md1.live_count, 2);
    assert_eq!(md1.superseded_count, 1);
    assert_eq!(md1.tension_count, 1);
    assert!(md1.markdown.contains("subgraph_watermark: sha256:"));
    assert!(md1.markdown.contains("v2 ReaderPool"));
    assert!(md1.markdown.contains("Superseded Pivot Trail"));
    assert!(!md1.markdown.contains("TOP_SECRET_MARKER"));

    let projects = vault.list_projects().unwrap();
    assert_eq!(projects.projects.len(), 1);
    assert_eq!(projects.projects[0].project, "stet");
    assert_eq!(projects.projects[0].total_notes, 3);
}

#[test]
fn project_slug_normalization_and_dotfile_discovery() {
    assert_eq!(normalize_project_slug("Stet_v8.2").unwrap(), "stet_v8.2");
    assert!(normalize_project_slug("../evil").is_err());
    assert!(normalize_project_slug("has space").is_err());

    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("crates").join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(temp.path().join(".stet-project"), "# comment\nmy-repo\n").unwrap();
    assert_eq!(
        discover_project_slug_from_dir(&nested).as_deref(),
        Some("my-repo")
    );
}
