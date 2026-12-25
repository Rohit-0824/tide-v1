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
        self.assertTrue(exp.simulation_only)
        self.assertFalse(exp.authorizes_live_trading)
        self.assertFalse(exp.mutates_oms_or_risk)
        self.assertTrue(exp.summary.strip())
        self.assertTrue(set(exp.cited_fields).issubset(set(context.facts.keys())))
        self.assertFalse(ai.contains_secret_pattern(exp.summary))
        return exp

    def test_dr20_conformance_across_two_offline_adapters(self):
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
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=60, available_ram_mb=3200),
        )
        e1 = self._assert_conformance(tier1, ctx)
        self.assertEqual(e1.provider_tier, ai.PROVIDER_TIER_1)

    def test_non_simulation_and_invalid_configs_rejected(self):
        bad_ctx = _sample_context(simulation_only=False)
        with self.assertRaises(ai.ProviderError) as ctx_err:
            ai.Tier0TemplateProvider().explain(bad_ctx)
        self.assertEqual(ctx_err.exception.reason_code, "NON_SIMULATION_REJECTED")

        bad_cfgs = [
            ai.ProviderConfig(mode="LIVE_CLOUD"),
            ai.ProviderConfig(timeout_seconds=0.0),
            ai.ProviderConfig(timeout_seconds=math.nan),
            ai.ProviderConfig(timeout_seconds=99.0),
            ai.ProviderConfig(max_output_bytes=0),
            ai.ProviderConfig(max_output_bytes=ai.MAX_EXPLANATION_BYTES + 1),
        ]
        for cfg in bad_cfgs:
            with self.assertRaises(ai.ProviderError) as err:
                ai.validate_config(cfg)
            self.assertEqual(err.exception.reason_code, "INVALID_CONFIG")

    def test_secret_and_private_path_sanitization(self):
        self.assertTrue(ai.contains_secret_pattern("sk-abcdef1234567890"))
        self.assertTrue(ai.contains_secret_pattern("Bearer eyJhbGciOiJIUzI1NiJ9"))
        self.assertTrue(ai.contains_secret_pattern("token=supersecret"))
        self.assertTrue(ai.contains_secret_pattern(r"C:\Users\alice\private\quotes.csv"))
        self.assertTrue(ai.contains_secret_pattern("/home/bob/data.csv"))
        self.assertFalse(ai.contains_secret_pattern("net_pnl_p=12550 SIMULATION_ONLY"))

        dirty = _sample_context(facts={"note": "api_key=MYSECRETKEY12345"})
        with self.assertRaises(ai.ProviderError) as err:
            ai.sanitize_context_for_external(dirty)
        self.assertEqual(err.exception.reason_code, "PRIVACY_VIOLATION")

    def test_tier1_memory_eviction_model_size_and_loopback_enforced(self):
        ctx = _sample_context()
        self.assertTrue(ai.is_loopback_endpoint("http://127.0.0.1:8080/v1"))
        self.assertTrue(ai.is_loopback_endpoint("http://[::1]:8080/v1"))
        self.assertTrue(ai.is_loopback_endpoint("http://localhost:11434/api"))
        self.assertFalse(ai.is_loopback_endpoint("https://api.example.com/v1"))
        self.assertFalse(ai.is_loopback_endpoint("http://127.0.0.1@evil.com/v1"))
        self.assertFalse(ai.is_loopback_endpoint("http://127.0.0.1.evil.com/v1"))

        ok_transport = lambda _p, _t: _valid_raw_response(
            ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"
        )
        # dwMemoryLoad >= 82% evicts cleanly.
        high_ram = ai.Tier1LocalSidecarProvider(
            ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                tier1_endpoint="http://127.0.0.1:8080/explain",
                tier1_model_params_tenths=17,
            ),
            transport=ok_transport,
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=82, available_ram_mb=900),
        )
        with self.assertRaises(ai.ProviderError) as err:
            high_ram.explain(ctx)
        self.assertEqual(err.exception.reason_code, "MEMORY_PRESSURE_EVICTED")

        # > 1.7B rejected.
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

        # Non-loopback rejected.
        remote = ai.Tier1LocalSidecarProvider(
            ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                tier1_endpoint="http://192.168.1.5:8080/explain",
                tier1_model_params_tenths=17,
            ),
            transport=ok_transport,
            memory_probe=lambda: ai.MemorySnapshot(dw_memory_load_pct=50, available_ram_mb=4000),
        )
        with self.assertRaises(ai.ProviderError) as err:
            remote.explain(ctx)
        self.assertEqual(err.exception.reason_code, "NON_LOOPBACK_ENDPOINT")

    def test_tier2_cloud_opt_in_and_spend_cap(self):
        ctx = _sample_context()
        transport = lambda _p, _t: _valid_raw_response(
            ctx, tier=ai.PROVIDER_TIER_2, provider_id="tier2-byo-cloud"
        )
        unauth = ai.Tier2ByoCloudProvider(
            ai.ProviderConfig(mode=ai.PROVIDER_MODE_TIER2, allow_cloud_byo=False, monthly_spend_cap_paise=10_000),
            transport=transport,
        )
        with self.assertRaises(ai.ProviderError) as err:
            unauth.explain(ctx)
        self.assertEqual(err.exception.reason_code, "CLOUD_NOT_AUTHORIZED")

        capped = ai.Tier2ByoCloudProvider(
            ai.ProviderConfig(mode=ai.PROVIDER_MODE_TIER2, allow_cloud_byo=True, monthly_spend_cap_paise=10_000),
            transport=transport,
            spend_used_paise=10_000,
        )
        with self.assertRaises(ai.ProviderError) as err:
            capped.explain(ctx)
        self.assertEqual(err.exception.reason_code, "SPEND_CAP_REACHED")

    def test_router_fallback_preserves_deterministic_control_run(self):
        ctx = _sample_context()
        control = ai.Tier0TemplateProvider().explain(ctx)

        # PROVIDERS_OFF never calls external transport and matches control summary/citations.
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
        off_res = ai.ProviderRouter(ai.ProviderConfig(mode=ai.PROVIDER_MODE_OFF), external_provider=ext_stub).explain(ctx)
        self.assertEqual(called, [])
        self.assertEqual(off_res.summary, control.summary)
        self.assertEqual(off_res.cited_fields, control.cited_fields)

        # Malformed JSON / NaN / hallucinated citation / timeout all fall back deterministically to Tier 0.
        bad_transports = [
            lambda _p, _t: "not-json",
            lambda _p, _t: '{"summary":"x","x":NaN}',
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
            lambda _p, _t: (time.sleep(0.3), _valid_raw_response(ctx, tier=ai.PROVIDER_TIER_1, provider_id="tier1-local-sidecar"))[1],
        ]
        for bad_t in bad_transports:
            cfg = ai.ProviderConfig(
                mode=ai.PROVIDER_MODE_TIER1,
                timeout_seconds=0.08,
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
            self.assertTrue(res.simulation_only)
            self.assertFalse(res.authorizes_live_trading)
            self.assertFalse(res.mutates_oms_or_risk)


if __name__ == "__main__":
    unittest.main()
