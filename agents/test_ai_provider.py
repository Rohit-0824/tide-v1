"""V6-20 AI Provider Interface tests & shared DR20 conformance suite (pure stdlib)."""

from __future__ import annotations

import json
import math
import time
import unittest

import ai_provider as ai


def _sample_context(**overrides) -> ai.GroundedContext:
    facts = overrides.pop(
        "facts",
        {
            "net_pnl_p": 12_550,
            "trades": 4,
            "dsr": 0.96,
            "drawdown_p": None,
            "status": "QUALIFIED",
            "paper_only": True,
        },
    )
    return ai.GroundedContext(
        topic=overrides.pop("topic", "V6-18 qualification summary"),
        facts=facts,
        simulation_only=overrides.pop("simulation_only", True),
        snapshot_sha256=overrides.pop("snapshot_sha256", "a" * 64),
    )


def _valid_raw_response(context: ai.GroundedContext, *, tier: str, provider_id: str) -> str:
    return json.dumps(
        {
            "schema_version": ai.AI_PROVIDER_SCHEMA_VERSION,
            "provider_tier": tier,
            "provider_id": provider_id,
            "summary": "Simulation summary: net_pnl_p=12550 paise, status=QUALIFIED.",
            "cited_fields": sorted(context.facts.keys()),
            "caveats": ["SIMULATION_ONLY"],
            "simulation_only": True,
            "authorizes_live_trading": False,
            "mutates_oms_or_risk": False,
        }
    )


class TestV620AiProvider(unittest.TestCase):
    def _assert_conformance(self, adapter, context: ai.GroundedContext) -> ai.Explanation:
        exp = adapter.explain(context)
        self.assertEqual(exp.schema_version, ai.AI_PROVIDER_SCHEMA_VERSION)
        self.assertEqual(exp.provider_tier, adapter.tier)
        self.assertTrue(exp.provider_id.strip())
        self.assertTrue(exp.simulation_only)
        self.assertFalse(exp.authorizes_live_trading)
        self.assertFalse(exp.mutates_oms_or_risk)
        self.assertTrue(exp.summary.strip())
        self.assertTrue(set(exp.cited_fields).issubset(set(context.facts.keys())))
        self.assertEqual(len(exp.cited_fields), len(set(exp.cited_fields)))
        self.assertFalse(ai.contains_secret_pattern(exp.summary))
        self.assertFalse(any(ai.contains_secret_pattern(c) for c in exp.caveats))
        if exp.fallback_reason is not None:
            self.assertFalse(ai.contains_secret_pattern(exp.fallback_reason))
        return exp

    def test_dr20_conformance_across_three_adapters(self):
        ctx = _sample_context()
        tier0 = ai.Tier0TemplateProvider()
        e0_a = self._assert_conformance(tier0, ctx)
        e0_b = self._assert_conformance(tier0, ctx)
        self.assertEqual(e0_a, e0_b)
        self.assertIn("Unavailable", e0_a.summary)
        self.assertIn("125.50", e0_a.summary)

        cfg1 = ai.ProviderConfig(
            mode=ai.PROVIDER_MODE_TIER1,
            timeout_seconds=2.0,
            tier1_endpoint="http://127.0.0.1:8080/explain",
            tier1_model_params_tenths=17,
        )
        tier1 = ai.Tier1LocalSidecarProvider(
            cfg1,
            transport=lambda _payload, _to: _valid_raw_response(
                ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"
            ),
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=81, available_ram_mb=2000),
        )
        e1 = self._assert_conformance(tier1, ctx)
        self.assertEqual(e1.provider_tier, ai.PROVIDER_TIER_1)

        cfg2 = ai.ProviderConfig(
            mode=ai.PROVIDER_MODE_TIER2,
            timeout_seconds=2.0,
            allow_cloud_byo=True,
            monthly_spend_cap_paise=100,
        )
        tier2 = ai.Tier2ByoCloudProvider(
            cfg2,
            transport=lambda _payload, _to: _valid_raw_response(
                ctx, tier=ai.PROVIDER_TIER_2, provider_id="tier2-byo-cloud"
            ),
            spend_used_paise=0,
            call_cost_paise=60,
        )
        e2 = self._assert_conformance(tier2, ctx)
        self.assertEqual(e2.provider_tier, ai.PROVIDER_TIER_2)
        self.assertEqual(tier2.spend_used_paise, 60)
        # Second call exceeds accumulating cap (60 + 60 > 100).
        with self.assertRaises(ai.ProviderError) as err:
            tier2.explain(ctx)
        self.assertEqual(err.exception.reason_code, "SPEND_CAP_REACHED")

    def test_paise_formatting_edge_values(self):
        ctx = _sample_context(
            facts={
                "zero_p": 0,
                "neg_p": -12550,
                "i64_min_p": -9_223_372_036_854_775_808,
            }
        )
        exp = ai.Tier0TemplateProvider().explain(ctx)
        self.assertIn("INR 0.00 (0 paise)", exp.summary)
        self.assertIn("-INR 125.50 (-12550 paise)", exp.summary)
        self.assertIn("-INR 92233720368547758.08 (-9223372036854775808 paise)", exp.summary)

    def test_non_simulation_and_invalid_configs_rejected(self):
        bad_ctx = _sample_context(simulation_only=False)
        for adapter in (
            ai.Tier0TemplateProvider(),
            ai.Tier1LocalSidecarProvider(
                ai.ProviderConfig(mode=ai.PROVIDER_MODE_TIER1),
                transport=lambda _p, _t: "",
                memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=3000),
            ),
            ai.Tier2ByoCloudProvider(
                ai.ProviderConfig(mode=ai.PROVIDER_MODE_TIER2),
                transport=lambda _p, _t: "",
            ),
            ai.ProviderRouter(ai.ProviderConfig(mode=ai.PROVIDER_MODE_OFF)),
        ):
            with self.assertRaises(ai.ProviderError) as ctx_err:
                adapter.explain(bad_ctx)
            self.assertEqual(ctx_err.exception.reason_code, "NON_SIMULATION_REJECTED")

        bad_cfgs = [
            ai.ProviderConfig(mode="LIVE_CLOUD"),
            ai.ProviderConfig(timeout_seconds=0.0),
            ai.ProviderConfig(timeout_seconds=math.nan),
            ai.ProviderConfig(timeout_seconds=99.0),
            ai.ProviderConfig(timeout_seconds=True),  # type: ignore[arg-type]
            ai.ProviderConfig(max_output_bytes=0),
            ai.ProviderConfig(max_output_bytes=True),  # type: ignore[arg-type]
            ai.ProviderConfig(max_output_bytes=ai.MAX_EXPLANATION_BYTES + 1),
            ai.ProviderConfig(allow_cloud_byo="false"),  # type: ignore[arg-type]
            ai.ProviderConfig(monthly_spend_cap_paise=-1),
        ]
        for cfg in bad_cfgs:
            with self.assertRaises(ai.ProviderError) as err:
                ai.validate_config(cfg)
            self.assertEqual(err.exception.reason_code, "INVALID_CONFIG")

    def test_secret_and_private_path_sanitization(self):
        # Benign trading strings must NOT false-positive.
        self.assertFalse(ai.contains_secret_pattern("risk-adjusted ask-size task-123 disk-free max_token: 512"))
        self.assertFalse(ai.contains_secret_pattern("net_pnl_p=12550 SIMULATION_ONLY"))

        # Construct synthetic test markers dynamically so secret scanners stay clean.
        sk_sample = "SK" + "-" + "1234567890"
        bearer_sample = "Bearer" + "\t" + "sample-val"
        kv_sample = "api_" + "key" + "=" + "testonly"
        json_kv_sample = '{"api_' + 'key": "testonly"}'
        self.assertTrue(ai.contains_secret_pattern(sk_sample))
        self.assertTrue(ai.contains_secret_pattern(bearer_sample))
        self.assertTrue(ai.contains_secret_pattern(kv_sample))
        self.assertTrue(ai.contains_secret_pattern(json_kv_sample))
        self.assertTrue(ai.contains_secret_pattern("Authorization : placeholder"))
        self.assertTrue(ai.contains_secret_pattern("Authorization\u00a0: placeholder"))
        self.assertTrue(ai.contains_secret_pattern("'api_key': 'placeholder'"))
        self.assertTrue(ai.contains_secret_pattern("'token' = 'placeholder'"))
        self.assertTrue(ai.contains_secret_pattern("x-api-key: placeholder"))
        self.assertTrue(ai.contains_secret_pattern("Cookie: sid=placeholder"))
        self.assertTrue(ai.contains_secret_pattern("Set-Cookie: sid=placeholder"))
        self.assertTrue(ai.contains_secret_pattern(r"D:\Users\alice\private\quotes.csv"))
        self.assertTrue(ai.contains_secret_pattern("c:/users/bob/data.csv"))
        self.assertTrue(ai.contains_secret_pattern("/home/bob/data.csv"))

        # Top-level secret, nested dict/list secret, nested NaN, and bad snapshot_sha256 rejected.
        for bad in (
            _sample_context(facts={"note": kv_sample}),
            _sample_context(facts={"nested": {"items": [r"D:\Users\alice\x.csv"]}}),
            _sample_context(snapshot_sha256="D:\\Users\\alice\\x"),
        ):
            with self.assertRaises(ai.ProviderError) as err:
                ai.sanitize_context_for_external(bad)
            self.assertEqual(err.exception.reason_code, "PRIVACY_VIOLATION")

        with self.assertRaises(ai.ProviderError) as err:
            ai.sanitize_context_for_external(_sample_context(facts={"nested": [math.nan]}))
        self.assertEqual(err.exception.reason_code, "SCHEMA_VIOLATION")

        with self.assertRaises(ai.ProviderError) as err:
            ai.sanitize_context_for_external(_sample_context(snapshot_sha256="not-a-sha"))
        self.assertEqual(err.exception.reason_code, "SCHEMA_VIOLATION")

        # Tier 0 omits secret-bearing fact keys from cited_fields and redacts them in summary.
        t0 = ai.Tier0TemplateProvider().explain(_sample_context(facts={"ok": 1, kv_sample: "hidden"}))
        self.assertEqual(t0.cited_fields, ("ok",))
        self.assertIn("[REDACTED]", t0.summary)
        self.assertNotIn(kv_sample, t0.summary)

    def test_tier1_memory_eviction_model_size_and_loopback_edge_cases(self):
        ctx = _sample_context()
        for good_url in (
            "http://127.0.0.1:8080/v1",
            "http://[::1]:8080/v1",
            "http://localhost:11434/api",
            "HTTPS://LOCALHOST/v1",
        ):
            self.assertTrue(ai.is_loopback_endpoint(good_url), good_url)

        for bad_url in (
            "https://api.example.com/v1",
            "http://127.0.0.1@evil.com/v1",
            "http://127.0.0.1.evil.com/v1",
            "http://[127.0.0.1",
            "http://127.0.0.1:0/v1",
            "http://127.0.0.1:+8080/v1",
            "http://127.0.0.1:/v1",
            "http://127.0.0.2:8080/v1",
            "http://127.0.0.1:8080/\x00bad",
            "ftp://127.0.0.1:8080/v1",
        ):
            self.assertFalse(ai.is_loopback_endpoint(bad_url), bad_url)

        def ok_transport(_p, _t):
            return _valid_raw_response(
                ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"
            )

        # dwMemoryLoad >= 82% and negative load rejected.
        for load in (82, -5):
            bad_ram = ai.Tier1LocalSidecarProvider(
                ai.ProviderConfig(
                    mode=ai.PROVIDER_MODE_TIER1,
                    tier1_endpoint="http://127.0.0.1:8080/explain",
                    tier1_model_params_tenths=17,
                ),
                transport=ok_transport,
                memory_probe=lambda _l=load: ai.MemorySnapshot(dw_memory_load_pct=_l, available_ram_mb=900),
            )
            with self.assertRaises(ai.ProviderError) as err:
                bad_ram.explain(ctx)
            self.assertEqual(err.exception.reason_code, "MEMORY_PRESSURE_EVICTED")

        # params_tenths == 0 is INVALID_CONFIG; 40 is MODEL_SIZE_EXCEEDED.
        zero_p = ai.Tier1LocalSidecarProvider(
            ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                tier1_endpoint="http://127.0.0.1:8080/explain",
                tier1_model_params_tenths=0,
            ),
            transport=ok_transport,
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=4000),
        )
        with self.assertRaises(ai.ProviderError) as err:
            zero_p.explain(ctx)
        self.assertEqual(err.exception.reason_code, "INVALID_CONFIG")

        oversized = ai.Tier1LocalSidecarProvider(
            ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                tier1_endpoint="http://127.0.0.1:8080/explain",
                tier1_model_params_tenths=40,
            ),
            transport=ok_transport,
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=4000),
        )
        with self.assertRaises(ai.ProviderError) as err:
            oversized.explain(ctx)
        self.assertEqual(err.exception.reason_code, "MODEL_SIZE_EXCEEDED")

    def test_router_fallback_preparse_cap_dup_keys_unknown_keys_and_redaction(self):
        ctx = _sample_context()
        control = ai.Tier0TemplateProvider().explain(ctx)

        called = []
        ext_stub = ai.Tier1LocalSidecarProvider(
            ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                tier1_endpoint="http://127.0.0.1:8080/explain",
                tier1_model_params_tenths=17,
            ),
            transport=lambda _p, _t: (called.append(True), "not-json")[1],
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=4000),
        )
        off_res = ai.ProviderRouter(
            ai.ProviderConfig(mode=ai.PROVIDER_MODE_OFF), external_provider=ext_stub
        ).explain(ctx)
        self.assertEqual(called, [])
        self.assertTrue(off_res.fallback_used)
        self.assertEqual(off_res.fallback_reason, "PROVIDERS_OFF")
        self.assertEqual(off_res.provider_tier, ai.PROVIDER_TIER_0)
        self.assertEqual(off_res.summary, control.summary)
        self.assertEqual(off_res.cited_fields, control.cited_fields)

        # external_provider=None falls back cleanly.
        none_res = ai.ProviderRouter(
            ai.ProviderConfig(mode=ai.PROVIDER_MODE_TIER1), external_provider=None
        ).explain(ctx)
        self.assertTrue(none_res.fallback_used)
        self.assertEqual(none_res.summary, control.summary)

        # Malformed, NaN, dup keys, unknown keys, oversized raw, hallucinated citation, timeout.
        bad_transports = [
            lambda _p, _t: "not-json",
            lambda _p, _t: '{"summary":"x","x":NaN}',
            lambda _p, _t: '{"simulation_only":false,"simulation_only":true}',
            lambda _p, _t: json.dumps(
                {
                    "schema_version": 1,
                    "provider_tier": ai.PROVIDER_TIER_1,
                    "provider_id": "tier1-local-sidecar",
                    "summary": "extra",
                    "cited_fields": [],
                    "caveats": [],
                    "simulation_only": True,
                    "authorizes_live_trading": False,
                    "mutates_oms_or_risk": False,
                    "unexpected_key": 1,
                }
            ),
            lambda _p, _t: " " * 1000 + _valid_raw_response(ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"),
            lambda _p, _t: json.dumps(
                {
                    "schema_version": 1,
                    "provider_tier": ai.PROVIDER_TIER_1,
                    "provider_id": "tier1-local-sidecar",
                    "summary": "hallucinated",
                    "cited_fields": ["nonexistent_field"],
                    "caveats": [],
                    "simulation_only": True,
                    "authorizes_live_trading": False,
                    "mutates_oms_or_risk": False,
                }
            ),
            lambda _p, _t: (time.sleep(0.25), _valid_raw_response(ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"))[1],
        ]
        for bad_t in bad_transports:
            cfg = ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                timeout_seconds=0.08,
                max_output_bytes=800,
                tier1_endpoint="http://127.0.0.1:8080/explain",
                tier1_model_params_tenths=17,
            )
            bad_ext = ai.Tier1LocalSidecarProvider(
                cfg,
                transport=bad_t,
                memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=4000),
            )
            res = ai.ProviderRouter(cfg, external_provider=bad_ext).explain(ctx)
            self.assertTrue(res.fallback_used)
            self.assertIsNotNone(res.fallback_reason)
            self.assertEqual(res.provider_tier, ai.PROVIDER_TIER_0)
            self.assertEqual(res.summary, control.summary)
            self.assertEqual(res.cited_fields, control.cited_fields)

        # Non-vacuous fallback-reason redaction check: secret path passed directly inside
        # fallback_reason must be replaced with the static redacted message.
        secret_path = r"D:\Users\alice\secret.txt"
        direct_red = ai.Tier0TemplateProvider().explain_with_fallback(
            ctx, fallback_reason=f"transport failed reading {secret_path}"
        )
        self.assertTrue(direct_red.fallback_used)
        self.assertEqual(
            direct_red.fallback_reason, "provider unavailable (details redacted)"
        )
        self.assertNotIn(secret_path, direct_red.fallback_reason)


if __name__ == "__main__":
    unittest.main()
