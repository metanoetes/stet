#!/usr/bin/env python3
"""Unit tests for the `wen` (文) Chinese-thought & character memome crawler."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wen  # noqa: E402


def make_node(
    nid: str,
    kind: str,
    content: str,
    *,
    visibility: str = "staged",
    author_role: str = "human",
    parent_id: Optional[str] = None,
    created_at: int = 1_798_000_000_000,
    meta: Optional[Dict[str, Any]] = None,
    local_meta: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    return {
        "id": nid,
        "kind": kind,
        "content": content,
        "visibility": visibility,
        "author_role": author_role,
        "parent_id": parent_id,
        "created_at": created_at,
        "meta_json": json.dumps(meta) if meta else None,
        "local_meta_json": json.dumps(local_meta) if local_meta else None,
    }


def make_arrow(
    aid: str,
    src: str,
    dst: str,
    atype: str,
    *,
    role: str = "associative",
    status: str = "canon",
    weight: float = 1.0,
    valid_until: Optional[int] = None,
    canon_hits: int = 0,
    ghost_hits: int = 0,
    votes: int = 0,
) -> Dict[str, Any]:
    return {
        "id": aid,
        "source_id": src,
        "target_id": dst,
        "type": atype,
        "role": role,
        "status": status,
        "weight": weight,
        "valid_until": valid_until,
        "canon_hits": canon_hits,
        "ghost_hits": ghost_hits,
        "votes": votes,
    }


class FakeDaemonClient:
    def __init__(self, support_native: bool = False) -> None:
        self.support_native = support_native
        self.calls: List[tuple] = []

    def try_call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Optional[Any]:
        self.calls.append(("try_call", method, params))
        if method == "emit_crawler_finding":
            if self.support_native:
                return {"emitted": True, "finding_node_id": "f_native_1", "arrow_ids": ["a_1"]}
            return None
        if method == "set_memome_flag":
            return {"ok": True} if self.support_native else None
        return None

    def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        self.calls.append(("call", method, params))
        if method == "propose_node":
            return {"node": {"id": "n_bot_1"}, "proposed_arrows": [{"id": "a_prop_1"}]}
        raise AssertionError(f"unexpected call {method}")


class TestWenPrivacyAndInsulation(unittest.TestCase):
    def test_transitive_vault_only_and_pruned_fail_closed(self) -> None:
        now = 1_798_200_000_000
        nodes = [
            make_node("priv_root", "block", "Private diary thoughts on grief", visibility="vault_only"),
            make_node("priv_child", "block", "Child paragraph inheriting vault_only", parent_id="priv_root"),
            make_node("priv_reply", "turn_user", "Reply to private child about grief and memory"),
            make_node("otr_node", "block", "Off the record scratchpad thoughts", local_meta={"off_the_record": True}),
            make_node("pruned_node", "block", "Pruned draft paragraph", local_meta={"ui_state": "pruned"}),
            make_node("pub_meme", "meme", "i am not the voice; i am what listens", visibility="public"),
            make_node("pub_block", "block", "Listening is not passive audio reception; it is sovereign attention across the whole mind."),
        ]
        arrows = [
            make_arrow("a1", "priv_reply", "priv_child", "replies_to", role="causal"),
            make_arrow("a2", "pub_block", "pub_meme", "tagged_with"),
            make_arrow("a3", "priv_child", "pub_meme", "tagged_with"),
        ]
        g = wen.build_memome_graph(nodes, arrows, [], now)
        self.assertIn("pub_meme", g.nodes)
        self.assertIn("pub_block", g.nodes)
        for hidden in ("priv_root", "priv_child", "priv_reply", "otr_node", "pruned_node"):
            self.assertNotIn(hidden, g.nodes)
        # Arrow touching priv_child must be excluded too
        self.assertEqual(len(g.arrows), 1)
        self.assertEqual(g.arrows[0]["id"], "a2")

    def test_noise_memes_and_superhubs_are_insulated(self) -> None:
        now = 1_798_200_000_000
        self.assertTrue(wen.is_noise_meme_label("if"))
        self.assertTrue(wen.is_noise_meme_label("p pubkey"))
        self.assertTrue(wen.is_noise_meme_label("2026-12-23-session-log"))
        self.assertTrue(wen.is_noise_meme_label("foo_bar_baz"))
        self.assertFalse(wen.is_noise_meme_label("in the beginning was the logos"))
        self.assertFalse(wen.is_noise_meme_label("scar"))
        self.assertFalse(wen.is_noise_meme_label("心"))

        nodes = [
            make_node("m_noise", "meme", "if", visibility="public"),
            make_node("m_super", "meme", "generic topic hub", visibility="public"),
            make_node("m_real", "meme", "non-coercive alignment", visibility="public"),
            make_node("b_1", "block", "Real coercion stores elastic tension that recoils once pressure lifts."),
        ]
        arrows = [make_arrow("ar_real", "b_1", "m_real", "tagged_with")]
        # Give m_super 80 tag edges and 0 epistemic edges -> insulated super-hub
        for i in range(80):
            bn = f"b_s_{i}"
            nodes.append(make_node(bn, "block", f"Paragraph {i} mentioning generic topic hub in passing."))
            arrows.append(make_arrow(f"as_{i}", bn, "m_super", "tagged_with"))

        g = wen.build_memome_graph(nodes, arrows, [], now)
        self.assertIn("m_noise", g.insulated_ids)
        self.assertIn("m_super", g.insulated_ids)
        self.assertNotIn("m_real", g.insulated_ids)

        with tempfile.TemporaryDirectory() as td:
            st = wen.WenStateStore(Path(td))
            hotspots = wen.score_hotspots(g, st, now, focus="memes")
            ids = [h.node_id for h in hotspots]
            self.assertEqual(ids, ["m_real"])


class TestWenEpigeneticsAndRefractory(unittest.TestCase):
    def test_human_epistasis_and_hard_inhibit_inheritance(self) -> None:
        now = 1_798_200_000_000
        flags = [
            # Soft human inhibit + automated promote: human epistasis must cap combined <= human_mult
            wen.LocalFlag("n_soft", "wen", "inhibit", 2.0, "human", "affinity", updated_at=now),
            wen.LocalFlag("n_soft", "wen", "promote", 4.0, "crawler", "affinity", updated_at=now),
            # Hard human inhibit on parent
            wen.LocalFlag("doc_root", "wen", "inhibit", 5.0, "human", "affinity", updated_at=now),
        ]
        aff, _, _ = wen.compute_epigenetic_affinity(flags, now)
        self.assertLess(aff["n_soft"], 1.0)
        self.assertEqual(aff["doc_root"], 0.0)

        nodes = [
            make_node("doc_root", "block", "# Essay Root\nSome intro text about memory and attention."),
            make_node("child_1", "block", "Child block discussing how attention focuses and fades over long intervals.", parent_id="doc_root"),
        ]
        g = wen.build_memome_graph(nodes, [], flags, now)
        self.assertEqual(wen.effective_affinity(g, "doc_root"), 0.0)
        self.assertEqual(wen.effective_affinity(g, "child_1"), 0.0)

    def test_exponential_refractory_recovery(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            st = wen.WenStateStore(Path(td))
            t0 = 1_798_000_000_000
            self.assertEqual(st.refractory_factor("m1", t0), 1.0)
            st.record_visit("m1", emitted=True, now=t0)
            # Immediately after emit: strongly suppressed (~0.04)
            f0 = st.refractory_factor("m1", t0)
            self.assertLess(f0, 0.08)
            # After 1 half-life (72h): ~52% recovered
            f1 = st.refractory_factor("m1", t0 + wen.EMIT_REFRACTORY_HALF_LIFE_MS)
            self.assertGreater(f1, 0.45)
            self.assertLess(f1, 0.60)
            # After 5 half-lives: ~97% recovered -> 1.0
            f5 = st.refractory_factor("m1", t0 + 5 * wen.EMIT_REFRACTORY_HALF_LIFE_MS)
            self.assertGreater(f5, 0.96)


class TestWenValidationAndCrawl(unittest.TestCase):
    def test_validate_wen_reply_accepts_and_rejects(self) -> None:
        good = json.dumps(
            {
                "action": "GLOSS",
                "mode": "both",
                "characters": "聽",
                "pinyin": "tīng",
                "source": "《庄子·人间世》",
                "original_quote": "无听之以耳而听之以心，无听之以心而听之以气。",
                "snippet": "Traditional 聽 stacks ear (耳), sovereign/king (王), and heart-mind (心), casting listening as undivided sovereign attention rather than passive intake.",
                "divergence_or_edge": "Zhuangzi empties the listener into receptive qi, whereas a personal witness retains agency.",
                "salience": 0.84,
                "rationale": "Sharpens listening vs voice distinction.",
            },
            ensure_ascii=False,
        )
        gloss, err = wen.validate_wen_reply(good)
        self.assertIsNone(err)
        assert gloss is not None
        self.assertIn("【文 · 字与典】聽 (tīng)", gloss.formatted_card)
        self.assertIn("Edge:", gloss.formatted_card)

        # Reject repeat of recently used character
        gloss2, err2 = wen.validate_wen_reply(good, avoid_characters=["聽"])
        self.assertIsNone(gloss2)
        self.assertIn("repeated", err2 or "")

        # Reject missing CJK
        no_cjk = json.dumps(
            {
                "action": "GLOSS",
                "mode": "character",
                "characters": "ting",
                "pinyin": "tīng",
                "source": "Shuowen",
                "original_quote": "",
                "snippet": "Listening means paying careful attention with the mind and ear together.",
                "divergence_or_edge": "",
                "salience": 0.8,
                "rationale": "test",
            }
        )
        g_bad, e_bad = wen.validate_wen_reply(no_cjk)
        self.assertIsNone(g_bad)
        self.assertIn("CJK", e_bad or "")

        # Reject cliché
        cliche = json.dumps(
            {
                "action": "GLOSS",
                "mode": "thought",
                "characters": "千里",
                "pinyin": "qiān lǐ",
                "source": "《道德经》",
                "original_quote": "千里之行，始于足下。",
                "snippet": "A journey of a thousand miles begins with a single step in every endeavor.",
                "divergence_or_edge": "",
                "salience": 0.9,
                "rationale": "test",
            },
            ensure_ascii=False,
        )
        g_cl, e_cl = wen.validate_wen_reply(cliche)
        self.assertIsNone(g_cl)
        self.assertIn("cliché", e_cl or "")

        # Reject low salience
        low_sal = json.loads(good)
        low_sal["salience"] = 0.40
        g_ls, e_ls = wen.validate_wen_reply(json.dumps(low_sal, ensure_ascii=False))
        self.assertIsNone(g_ls)
        self.assertIn("admission floor", e_ls or "")

        # Clean NO_OP
        g_no, e_no = wen.validate_wen_reply('{"action":"NO_OP","reason":"pure build log"}')
        self.assertIsNone(g_no)
        self.assertIn("NO_OP", e_no or "")

    def test_pause_release_gate_blocks_code_patch(self) -> None:
        code_patch = wen.ReceptivePatch(
            anchor_id="n_code",
            anchor_kind="block",
            anchor_title="cargo build script",
            anchor_text="```rust\npub fn foo(x: usize) -> usize {\n  let y = x + 1;\n  println!(\"{y}\");\n}\n```",
            walk_path=["n_code"],
            essay_context=None,
            linked_memes=[],
            typed_relations=[],
            neighbor_excerpts=[],
            boundary_insulators=[],
            total_chars=80,
            evidence_hash="abc",
        )
        ok, reason = wen.passes_pause_release_gate(code_patch)
        self.assertFalse(ok)
        self.assertIn("code", reason)

    def test_crawl_emit_native_and_fallback_and_dedup(self) -> None:
        now = 1_798_200_000_000
        nodes = [
            make_node("m1", "meme", "i am not the voice; i am what listens", visibility="public", created_at=now - 1000),
            make_node("m2", "meme", "love looks different: set free or hold close", visibility="public", created_at=now - 2000),
            make_node("b1", "block", "Listening is sovereign presence rather than the interior chatter that loops in the foreground.", created_at=now - 1500),
        ]
        arrows = [
            make_arrow("a1", "m1", "m2", "stet:entails"),
            make_arrow("a2", "b1", "m1", "tagged_with"),
        ]
        g = wen.build_memome_graph(nodes, arrows, [], now)

        replies = iter(
            [
                json.dumps(
                    {
                        "action": "GLOSS",
                        "mode": "character",
                        "characters": "聽",
                        "pinyin": "tīng",
                        "source": "《说文解字》",
                        "original_quote": "",
                        "snippet": "Traditional 聽 stacks ear (耳), sovereign (王), and heart-mind (心): listening is an act of undivided sovereignty rather than passive hearing.",
                        "divergence_or_edge": "Confucian listening turns outward to ritual harmony, while your claim separates listener from inner monologue.",
                        "salience": 0.85,
                        "rationale": "Anchors listening hotspot.",
                    },
                    ensure_ascii=False,
                ),
                json.dumps(
                    {
                        "action": "GLOSS",
                        "mode": "thought",
                        "characters": "縱",
                        "pinyin": "zòng",
                        "source": "《道德经》第五十一章",
                        "original_quote": "生而不有，为而不恃，长而不宰。",
                        "snippet": "To nurture without possessing and guide without dominating captures why real love alternates between holding close and releasing.",
                        "divergence_or_edge": "Laozi stays cool and impersonal; Christian love releases from fierce personal devotion.",
                        "salience": 0.82,
                        "rationale": "Anchors love-release hotspot.",
                    },
                    ensure_ascii=False,
                ),
            ]
        )

        with tempfile.TemporaryDirectory() as td:
            st = wen.WenStateStore(Path(td))
            fake_fallback = FakeDaemonClient(support_native=False)
            rep = wen.run_crawl(
                graph=g,
                state=st,
                llm_call=lambda _s, _u: next(replies),
                model_name="deepseek-chat",
                steps=2,
                focus="memes",
                walk_hops=0,
                seed=7,
                emit=True,
                client=fake_fallback,
            )
            self.assertEqual(rep["emitted_count"], 2)
            propose_calls = [c for c in fake_fallback.calls if c[1] == "propose_node"]
            self.assertEqual(len(propose_calls), 2)
            self.assertEqual(propose_calls[0][2]["proposed_arrows"][0]["type"], wen.PRED_CHINESE_GLOSS)
            # Cooldowns & recent chars persisted
            self.assertEqual(len(st.recent_characters()), 2)

            # Native transport check (including `compiles_from` provenance & `emitted=False` handling)
            fake_native = FakeDaemonClient(support_native=True)
            patch = wen.dilate_receptive_patch(g, "m1", ["m1"])
            gloss = wen.validate_wen_reply(wen.mock_llm_reply(patch))[0]
            out = wen.emit_gloss_to_daemon(
                fake_native,
                patch,
                gloss,
                "deepseek-chat",
                gene_node_id="gene_wen_1",
            )
            self.assertEqual(out["transport"], "emit_crawler_finding")
            arrow_calls = [c for c in fake_native.calls if c[1] == "propose_arrow"]
            self.assertEqual(len(arrow_calls), 1)
            self.assertEqual(arrow_calls[0][2]["role"], "compilation")
            self.assertEqual(arrow_calls[0][2]["type"], "compiles_from")
            self.assertEqual(arrow_calls[0][2]["target_id"], "gene_wen_1")

    def test_security_privacy_propagation_and_url_key_guards(self) -> None:
        now = 1_750_000_000_000
        nodes = [
            {"id": "vo_root", "kind": "block", "visibility": "vault_only", "content": "secret", "created_at": now},
            {"id": "span_quote", "kind": "span", "visibility": "public", "content": "quote of secret", "created_at": now},
            {"id": "merged_pub", "kind": "block", "visibility": "public", "content": "synthesis", "created_at": now},
            {"id": "secret_meme", "kind": "meme", "visibility": "public", "content": "private diary", "created_at": now},
            {"id": "open_node", "kind": "block", "visibility": "public", "content": "public note", "created_at": now},
        ]
        arrows = [
            {"id": "a1", "source_id": "span_quote", "target_id": "vo_root", "role": "structural", "type": "span_of", "status": "canon"},
            {"id": "a2", "source_id": "merged_pub", "target_id": "vo_root", "role": "causal", "type": "merges", "status": "pruned"},
            {"id": "a3", "source_id": "vo_root", "target_id": "secret_meme", "role": "associative", "type": "tagged_with", "status": "canon"},
        ]
        g = wen.build_memome_graph(nodes, arrows, [], now)
        self.assertNotIn("vo_root", g.nodes)
        self.assertNotIn("span_quote", g.nodes)
        self.assertNotIn("merged_pub", g.nodes)
        self.assertNotIn("secret_meme", g.nodes)
        self.assertIn("open_node", g.nodes)

        # URL / loopback / env-var guards
        self.assertTrue(wen.is_verified_loopback_http("http://127.0.0.1:11434/api/chat"))
        self.assertTrue(wen.is_verified_loopback_http("http://localhost:11434/api/chat"))
        self.assertFalse(wen.is_verified_loopback_http("http://localhost.evil.com/v1/chat"))
        with self.assertRaises(ValueError):
            wen.validate_llm_endpoint_url("file:///etc/passwd")
        with self.assertRaises(ValueError):
            wen.validate_llm_endpoint_url("http://localhost.evil.com/v1/chat")
        with self.assertRaises(ValueError):
            wen.load_api_key("STET_VAULT_KEY_HEX")
        self.assertIsNone(wen.load_api_key(None, allow_deepseek_fallback=False))

        # Cross-species flag isolation: pioneer inhibit must NOT bleed into wen
        pioneer_inhibit = wen.LocalFlag(
            target_id="open_node",
            species="pioneer",
            polarity="inhibit",
            strength=8.0,
            source="human",
            mark_kind="affinity",
        )
        g_all = wen.build_memome_graph(nodes, arrows, [pioneer_inhibit], now)
        g_wen = wen.graph_for_species(g_all, "wen")
        g_pioneer = wen.graph_for_species(g_all, "pioneer")
        self.assertEqual(wen.effective_affinity(g_wen, "open_node"), 1.0)
        self.assertEqual(wen.effective_affinity(g_pioneer, "open_node"), 0.0)

    def test_fetch_graph_from_daemon_requests_readable_only_and_fails_closed(self) -> None:
        now = 1_798_200_000_000

        class ConsoleClient:
            def __init__(self, echo_readable_only: bool) -> None:
                self.echo_readable_only = echo_readable_only
                self.calls: List[tuple] = []

            def try_call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Optional[Any]:
                self.calls.append(("try_call", method, params))
                if method == "list_memome_flags":
                    return {"flags": []}
                return None

            def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
                self.calls.append(("call", method, params))
                if method == "field_state":
                    resp: Dict[str, Any] = {
                        "scoped": "console",
                        "nodes": [
                            make_node("m1", "meme", "sovereign listening", visibility="public", created_at=now),
                            make_node(
                                "p1",
                                "turn_user",
                                "What does it mean to listen without collapsing into inner monologue over long spans of work?",
                                visibility="staged",
                                created_at=now,
                            ),
                        ],
                        "arrows": [],
                    }
                    if self.echo_readable_only:
                        resp["readable_only"] = True
                    return resp
                raise AssertionError(f"unexpected call {method}")

        with tempfile.TemporaryDirectory() as td:
            st = wen.WenStateStore(Path(td), species="wen")
            good = ConsoleClient(echo_readable_only=True)
            graph, seeds = wen.fetch_graph_from_daemon(good, st, now)
            self.assertIsNone(seeds)
            self.assertIn("p1", graph.nodes)
            self.assertIn("m1", graph.nodes)
            fs_calls = [c for c in good.calls if c[1] == "field_state"]
            self.assertEqual(len(fs_calls), 1)
            self.assertEqual(fs_calls[0][2]["scope"], "console")
            self.assertTrue(fs_calls[0][2]["include_dsh_turns"])
            self.assertTrue(fs_calls[0][2]["readable_only"])
            # Prompt stratum must yield hotspots
            prompt_hotspots = wen.score_hotspots(graph, st, now, focus="prompts")
            self.assertTrue(any(h.node_id == "p1" for h in prompt_hotspots))

            # Stale daemon returning `scoped: "console"` without `readable_only: True` MUST fail closed.
            stale = ConsoleClient(echo_readable_only=False)
            with self.assertRaises(RuntimeError):
                wen.fetch_graph_from_daemon(stale, st, now)


if __name__ == "__main__":
    unittest.main()
