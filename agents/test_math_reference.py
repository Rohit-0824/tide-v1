"""Independent Python stdlib reference oracle suite for V6-16 Slices 1 & 2.

Uses ONLY Python standard library (`fractions.Fraction`, `decimal.Decimal` at
80-digit precision, `struct`, `subprocess`) and invokes the compiled Rust
`agents.exe --math-eval` binary so real Rust outputs are checked against
independently derived binary64-exact mathematical references.

Note: Official NIST StRD NumAcc2-NumAcc4 raw dataset files are not bundled in
this repo and remain REQUIRES_PRIMARY_SOURCE_VERIFICATION.
"""

from __future__ import annotations

import math
import subprocess
import unittest
from decimal import ROUND_HALF_EVEN, Decimal, getcontext
from fractions import Fraction
from pathlib import Path

getcontext().prec = 80
getcontext().rounding = ROUND_HALF_EVEN

REPO_ROOT = Path(__file__).resolve().parents[1]
BIN_CANDIDATES = [
    REPO_ROOT / "lab" / "target" / "x86_64-pc-windows-gnu" / "debug" / "agents.exe",
    REPO_ROOT / "lab" / "target" / "debug" / "agents.exe",
]


def _find_agents_bin() -> Path:
    for p in BIN_CANDIDATES:
        if p.is_file():
            return p
    raise FileNotFoundError(
        "Compiled lab agents.exe not found; build lab --bin agents first."
    )


def _f2d(x: float) -> Decimal:
    fr = Fraction.from_float(x)
    return Decimal(fr.numerator) / Decimal(fr.denominator)


def _ulp_distance(a: float, b: float) -> int:
    import struct

    def _ordered(v: float) -> int:
        bits = struct.unpack(">Q", struct.pack(">d", 0.0 if v == 0.0 else v))[0]
        if bits & (1 << 63):
            return 0x10000000000000000 - bits
        return bits | (1 << 63)

    return abs(_ordered(a) - _ordered(b))


def _parse_f64_token(tok: str) -> float:
    return float(tok.split(":", 1)[0])


def _run_batch(commands: list[str]) -> list[str]:
    binary = _find_agents_bin()
    proc = subprocess.run(
        [str(binary), "--math-eval"],
        input="\n".join(commands) + "\n",
        text=True,
        capture_output=True,
        check=True,
    )
    return [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]


class TestV616RustVsStdlibOracle(unittest.TestCase):
    def _assert_rel(self, actual: float, expected: float, tol: float, label: str) -> None:
        self.assertTrue(math.isfinite(actual), f"{label}: non-finite {actual!r}")
        denom = max(abs(expected), 1e-308)
        err = abs(actual - expected) / denom
        self.assertLessEqual(err, tol, f"{label}: actual={actual!r} expected={expected!r} rel={err:.3e}")

    def test_returns_drawdown_dispersion_correlation_and_rolling(self) -> None:
        # Independent exact binary64 references
        sub = [1e-315, 2e-315, 3e-315, 4e-315]
        fs = [Fraction.from_float(x) for x in sub]
        mu = sum(fs) / len(fs)
        m2 = sum((x - mu) ** 2 for x in fs)
        sub_sd_s = float((Decimal(m2.numerator) / Decimal(m2.denominator * 3)).sqrt())
        sub_sd_p = float((Decimal(m2.numerator) / Decimal(m2.denominator * 4)).sqrt())

        d_lo, d_hi = _f2d(1e-300), _f2d(1e300)
        ln_up = float(d_hi.ln() - d_lo.ln())
        ln_dn = float(d_lo.ln() - d_hi.ln())

        eps = 2.0**-52
        nx = [1.0, 1.0 + eps, 1.0 + 2.0 * eps]
        ny = [1.0, 1.0 + eps, 1.0 + 3.0 * eps]
        fnx = [Fraction.from_float(x) for x in nx]
        fny = [Fraction.from_float(y) for y in ny]
        mx, my = sum(fnx) / 3, sum(fny) / 3
        cxx = sum((a - mx) ** 2 for a in fnx)
        cyy = sum((b - my) ** 2 for b in fny)
        cxy = sum((a - mx) * (b - my) for a, b in zip(fnx, fny))
        near_const_r = float(
            (Decimal(cxy.numerator) / Decimal(cxy.denominator))
            / (
                (Decimal(cxx.numerator) / Decimal(cxx.denominator)).sqrt()
                * (Decimal(cyy.numerator) / Decimal(cyy.denominator)).sqrt()
            )
        )

        def fmt_list(xs: list[float]) -> str:
            return ",".join(f"{x:.17e}" for x in xs)

        cmds = [
            "ARITH_PAISE 10000,10500,9975,10972",
            "LOG_PAISE 10000,10001",
            f"LOG_F64 {fmt_list([1e-300, 1e300])}",
            f"LOG_F64 {fmt_list([1e300, 1e-300])}",
            "COMPOUND 0.10,-1.0,-1.5",
            "DD_PAISE 100000,80000,500000,450000",
            "DD_RET -0.10,0.20,-0.25",
            "DD_RET 0.10,-1.0",
            "MEAN 1e308,1e308,1e308,1e308",
            "STD_S -1e308,1e308",
            "VAR_S 1e154,2e154,3e154,4e154",
            f"STD_S {fmt_list(sub)}",
            f"STD_P {fmt_list(sub)}",
            "COV_S 1e200,2e200,3e200,4e200|2e-200,3e-200,5e-200,4e-200",
            f"CORR {fmt_list(nx)}|{fmt_list(ny)}",
            "CORR 5.0,5.0,5.0,5.0|1.0,2.0,3.0,4.0",
            "ROLL_CORR 3 1,2,4,7,11|2,3,5,4,8",
            "MEAN -0.0,-0.0",
        ]
        outs = _run_batch(cmds)
        self.assertEqual(len(outs), len(cmds))

        # 0: ARITH_PAISE
        self.assertTrue(outs[0].startswith("OK_VEC "))
        vals0 = [_parse_f64_token(t) for t in outs[0][7:].split(",")]
        self._assert_rel(vals0[0], 0.05, 1e-14, "arith[0]")
        self._assert_rel(vals0[2], 997.0 / 9975.0, 1e-14, "arith[2]")

        # 1: LOG_PAISE
        val1 = _parse_f64_token(outs[1].split()[1])
        expected_lp = float((Decimal(10001) / Decimal(10000)).ln())
        self._assert_rel(val1, expected_lp, 1e-14, "log_paise")

        # 2-3: EXTREME LOG_F64
        self._assert_rel(_parse_f64_token(outs[2].split()[1]), ln_up, 1e-13, "ln_up")
        self._assert_rel(_parse_f64_token(outs[3].split()[1]), ln_dn, 1e-13, "ln_dn")

        # 4: Absorbing total loss still validates later invalid return
        self.assertEqual(outs[4], "ERR InvalidCompoundedReturn:2")

        # 5: Divergent drawdown paise
        parts5 = outs[5].split()
        self.assertEqual(parts5[0], "OK_DD")
        self._assert_rel(_parse_f64_token(parts5[1]), 0.20, 1e-14, "div_ratio")
        self.assertEqual(parts5[2:6], ["0", "1", "2", "1"])
        self.assertEqual(parts5[6:11], ["50000", "2", "3", "NONE", "1"])

        # 6-7: Return-anchored drawdown & total loss fail-closed
        parts6 = outs[6].split()
        self._assert_rel(_parse_f64_token(parts6[1]), 0.25, 1e-13, "dd_ret_ratio")
        self._assert_rel(float(parts6[6]), 0.27, 1e-13, "dd_ret_abs")
        self.assertEqual(outs[7], "ERR NonPositivePriceOrEquity:2")

        # 8-10: Extreme scaling mean, centered diff, representable variance
        self.assertEqual(_parse_f64_token(outs[8].split()[1]), 1e308)
        self._assert_rel(_parse_f64_token(outs[9].split()[1]), 1.41421356237309506e308, 1e-13, "B2")
        self._assert_rel(_parse_f64_token(outs[10].split()[1]), 1.66666666666666675e308, 1e-13, "B3")

        # 11-12: Subnormal stddev checked in exact ULP distance (<= 4 ULP)
        got_sd_s = _parse_f64_token(outs[11].split()[1])
        got_sd_p = _parse_f64_token(outs[12].split()[1])
        self.assertLessEqual(_ulp_distance(got_sd_s, sub_sd_s), 4)
        self.assertLessEqual(_ulp_distance(got_sd_p, sub_sd_p), 4)

        # 13: Mixed-scale covariance
        self._assert_rel(_parse_f64_token(outs[13].split()[1]), 4.0 / 3.0, 1e-13, "B4")

        # 14-15: Near-constant valid correlation & zero-variance unavailability
        self._assert_rel(_parse_f64_token(outs[14].split()[1]), near_const_r, 1e-12, "near_const")
        self.assertEqual(outs[15], "UNAVAIL ZeroVariance:x")

        # 16: Causal rolling correlation aligned with warmup
        self.assertTrue(outs[16].startswith("OK_OUTCOMES "))
        items = outs[16][len("OK_OUTCOMES "):].split(";")
        self.assertEqual(len(items), 5)
        self.assertEqual(items[0], "UN:Warmup:0:3")
        self.assertEqual(items[1], "UN:Warmup:1:3")
        self._assert_rel(_parse_f64_token(items[2][3:]), 1.0, 1e-13, "roll[2]")
        self._assert_rel(_parse_f64_token(items[3][3:]), 0.39735970711951313, 1e-13, "roll[3]")
        self._assert_rel(_parse_f64_token(items[4][3:]), 0.77513327939884047, 1e-13, "roll[4]")

        # 17: Canonical signed zero (+0.0 bit pattern)
        self.assertEqual(outs[17].split()[1].split(":")[1], "0000000000000000")

    def test_one_million_tiny_compounded_returns(self) -> None:
        exact = float((Decimal(1_000_000) * (Decimal(1) + _f2d(1e-16)).ln()).exp() - Decimal(1))
        payload = ",".join(["1e-16"] * 1_000_000)
        outs = _run_batch([f"COMPOUND {payload}"])
        self._assert_rel(_parse_f64_token(outs[0].split()[1]), exact, 1e-12, "1M_1e-16")

    def test_slice2_statistical_dependencies_vs_stdlib_oracle(self) -> None:
        import itertools

        def fmt_list(xs: list[float]) -> str:
            return ",".join(f"{x:.17e}" for x in xs)

        def ref_norm_cdf(x: float) -> float:
            return 0.5 * math.erfc(-x / math.sqrt(2.0))

        def ref_sharpe(xs: list[float], rf: float, ann: float | None = None) -> float:
            ex = [Fraction.from_float(x) - Fraction.from_float(rf) for x in xs]
            mu = sum(ex) / len(ex)
            var = sum((e - mu) ** 2 for e in ex) / (len(ex) - 1)
            sr = Decimal(mu.numerator) / Decimal(mu.denominator) / (
                Decimal(var.numerator) / Decimal(var.denominator)
            ).sqrt()
            if ann is not None:
                sr *= Decimal(str(ann)).sqrt()
            return float(sr)

        def ref_moments(xs: list[float]) -> tuple[float, float]:
            fs = [Fraction.from_float(x) for x in xs]
            n = len(fs)
            mu = sum(fs) / n
            m2 = sum((x - mu) ** 2 for x in fs) / n
            m3 = sum((x - mu) ** 3 for x in fs) / n
            m4 = sum((x - mu) ** 4 for x in fs) / n
            dm2 = Decimal(m2.numerator) / Decimal(m2.denominator)
            dm3 = Decimal(m3.numerator) / Decimal(m3.denominator)
            dm4 = Decimal(m4.numerator) / Decimal(m4.denominator)
            return float(dm3 / (dm2 * dm2.sqrt())), float(dm4 / (dm2 * dm2))

        def ref_cscv_pbo(mat: list[list[float]], s_parts: int) -> tuple[float, float, float, int]:
            t_rows = len(mat)
            m_cols = len(mat[0])
            blk = t_rows // s_parts
            half = s_parts // 2
            logits: list[float] = []
            overfit = 0
            losses = 0

            def score(vals: list[float]) -> float:
                n = len(vals)
                mu = sum(vals) / n
                var = sum((v - mu) ** 2 for v in vals) / (n - 1)
                if var == 0.0:
                    return 0.0 if mu == 0.0 else (math.inf if mu > 0.0 else -math.inf)
                return mu / math.sqrt(var)

            for is_blks in itertools.combinations(range(s_parts), half):
                is_set = set(is_blks)
                is_sc = []
                oos_sc = []
                for m in range(m_cols):
                    is_v = [mat[b * blk + r][m] for b in range(s_parts) if b in is_set for r in range(blk)]
                    oos_v = [mat[b * blk + r][m] for b in range(s_parts) if b not in is_set for r in range(blk)]
                    is_sc.append(score(is_v))
                    oos_sc.append(score(oos_v))
                best = 0
                for m in range(1, m_cols):
                    if is_sc[m] > is_sc[best]:
                        best = m
                tgt = oos_sc[best]
                lt = sum(1 for v in oos_sc if v < tgt)
                eq = sum(1 for v in oos_sc if v == tgt)
                w = (lt + 0.5 * (eq + 1)) / (m_cols + 1)
                lg = math.log(w / (1.0 - w))
                if lg <= 0.0:
                    overfit += 1
                if tgt < 0.0:
                    losses += 1
                logits.append(lg)
            n_sp = len(logits)
            return overfit / n_sp, losses / n_sp, sum(logits) / n_sp, n_sp

        rs = [0.01, 0.02, -0.01, 0.03, 0.0]
        skew_data = [1.0, 2.0, 2.0, 10.0]
        exp_skew, exp_kurt = ref_moments(skew_data)
        mat = [
            [0.05, 0.01, -0.01],
            [0.04, 0.015, 0.0],
            [0.06, 0.012, -0.005],
            [0.03, 0.011, 0.002],
            [-0.05, 0.010, 0.004],
            [-0.06, 0.014, 0.003],
            [-0.04, 0.013, 0.005],
            [-0.05, 0.011, 0.002],
        ]
        exp_pbo, exp_loss, exp_lgm, exp_nsp = ref_cscv_pbo(mat, 4)
        mat_str = "|".join(fmt_list(row) for row in mat)

        cmds = [
            f"SHARPE S 0.0 252.0 {fmt_list(rs)}",
            f"SKEW {fmt_list(skew_data)}",
            f"RAW_KURT {fmt_list(skew_data)}",
            "NORM_CDF -7.0",
            "NORM_CDF 3.5",
            "NORM_PPF 1e-10",
            "NORM_PPF 0.99",
            "PSR 0.5 0.0 101 0.0 3.0",
            "PSR 0.5 0.0 101 0.0 0.0",
            "DSR 0.5 NONE 10 100 0.0 3.0",
            "DSR 0.5 0.05 100 100 0.0 3.0",
            "MIN_TRL 0.5 0.0 0.0 3.0 0.95",
            "MIN_BTL 100 1.0",
            f"PBO 4 {mat_str}",
        ]
        outs = _run_batch(cmds)
        self.assertEqual(len(outs), len(cmds))

        # 0-2: Sharpe, Skewness, Raw Kurtosis
        self._assert_rel(_parse_f64_token(outs[0].split()[1]), ref_sharpe(rs, 0.0, 252.0), 1e-13, "sharpe_ann")
        self._assert_rel(_parse_f64_token(outs[1].split()[1]), exp_skew, 1e-13, "skew")
        self._assert_rel(_parse_f64_token(outs[2].split()[1]), exp_kurt, 1e-13, "raw_kurt")

        # 3-6: Normal CDF tails and PPF
        self._assert_rel(_parse_f64_token(outs[3].split()[1]), ref_norm_cdf(-7.0), 1e-12, "cdf_m7")
        self._assert_rel(_parse_f64_token(outs[4].split()[1]), ref_norm_cdf(3.5), 1e-13, "cdf_p35")
        z_m10 = _parse_f64_token(outs[5].split()[1])
        self._assert_rel(ref_norm_cdf(z_m10), 1e-10, 1e-11, "ppf_1e-10_rt")
        z_99 = _parse_f64_token(outs[6].split()[1])
        self._assert_rel(ref_norm_cdf(z_99), 0.99, 1e-12, "ppf_0.99_rt")

        # 7-8: PSR & excess-kurtosis rejection
        exp_psr = ref_norm_cdf(0.5 * math.sqrt(100.0) / math.sqrt(1.0 + 0.5 * 0.25))
        self._assert_rel(_parse_f64_token(outs[7].split()[1]), exp_psr, 1e-12, "psr")
        self.assertEqual(outs[8], "ERR InvalidParameter:raw_kurtosis")

        # 9-10: DSR missing trial variance & N=100 reference
        self.assertEqual(outs[9], "UNAVAIL MissingTrialDistribution")
        gamma = 0.5772156649015329
        # Compute independent z via Newton on math.erfc
        def ref_ppf(p: float) -> float:
            lo, hi = -10.0, 10.0
            for _ in range(100):
                mid = 0.5 * (lo + hi)
                if ref_norm_cdf(mid) < p:
                    lo = mid
                else:
                    hi = mid
            return 0.5 * (lo + hi)

        sr0 = math.sqrt(0.05) * (
            (1.0 - gamma) * ref_ppf(1.0 - 1.0 / 100.0)
            + gamma * ref_ppf(1.0 - 1.0 / (100.0 * math.e))
        )
        exp_dsr = ref_norm_cdf((0.5 - sr0) * math.sqrt(99.0) / math.sqrt(1.0 + 0.5 * 0.25))
        self._assert_rel(_parse_f64_token(outs[10].split()[1]), exp_dsr, 1e-11, "dsr_100")

        # 11-12: MinTRL & MinBTL
        exp_trl = 1.0 + 1.125 * (ref_ppf(0.95) / 0.5) ** 2
        self._assert_rel(_parse_f64_token(outs[11].split()[1]), exp_trl, 1e-11, "min_trl")
        self._assert_rel(_parse_f64_token(outs[12].split()[1]), 2.0 * math.log(100.0), 1e-13, "min_btl")

        # 13: CSCV PBO
        parts = outs[13].split()
        self.assertEqual(parts[0], "OK_PBO")
        self._assert_rel(_parse_f64_token(parts[1]), exp_pbo, 1e-13, "pbo")
        self._assert_rel(_parse_f64_token(parts[2]), exp_loss, 1e-13, "prob_oos_loss")
        self._assert_rel(_parse_f64_token(parts[3]), exp_lgm, 1e-13, "logit_mean")
        self.assertEqual(int(parts[4]), exp_nsp)

    def test_v6_18_qualify_experiment_end_to_end_via_real_agents_exe(self) -> None:
        import tempfile

        import experiments
        import qualification as qual
        from demo import quotes

        binary = _find_agents_bin()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg = (root / n for n in ("dev", "val", "hold", "reg"))
            for f in (dev, val, hold):
                f.mkdir()
            for day in range(3):
                (dev / f"{day}.csv").write_text(quotes(day, [("strong", 38)]), encoding="ascii")
            (val / "v.csv").write_text(quotes(5, [("strong", 38)]), encoding="ascii")
            (hold / "h.csv").write_text(quotes(7, [("strong", -9)]), encoding="ascii")
            code_file = root / "tracked.py"
            code_file.write_text("# e2e\n", encoding="utf-8")
            code_map = {"tracked.py": code_file}

            spec = {
                "schema": 2,
                "candidate_id": "e2e-v618",
                "instrument_id": "SYNTHETIC",
                "asset_class": "NSE_CASH_EQUITY",
                "currency": "INR",
                "data_classification": "TOP_OF_BOOK",
                "data_fidelity": "TOP_OF_BOOK",
                "decoder_version": "fixture-v1",
                "clock_precision": "REPORTED_MILLISECONDS",
                "sequence_capability": "UNAVAILABLE",
                "fee_policy": "lab-compatibility",
                "matcher_assumptions": "full-size fixture",
                "model_version": "frozen-lab",
                "quality_omissions": "synthetic",
                "session_completeness": "synthetic bounded",
                "session_calendar_version": "synthetic-v1",
                "tick_p": 1,
                "lot_size_shares": 1,
                "price_scale": 100,
                "permission": {
                    "classification": "SYNTHETIC",
                    "allowed_use": "PRIVATE_OFFLINE_RESEARCH",
                    "source": "generated fixture",
                    "terms_sha256": "0" * 64,
                },
                "execution_mode": "SIMULATION_ONLY",
                "hypothesis": "End-to-end Rust-to-Python V6-18 verification",
                "strategy_id": "strat-e2e",
                "strategy_version": "1.0.0",
                "validated_params": {"lookback": 5},
                "calibration_profile": "BASELINE",
                "cost_assumptions": {"brokerage_bps": 2.0},
                "git_revision": "d" * 40,
                "evaluation_criteria": {
                    "min_sessions": 4,
                    "min_trades": 4,
                    "min_psr": 0.90,
                    "min_dsr": 0.80,
                    "max_pbo": 0.50,
                    "require_positive_net": True,
                    "require_positive_2x_cost_shock": True,
                    "confidence_level": 0.95,
                    "target_annualized_sr": 1.0,
                },
                "seed_schedule": {"master_seed": 20261219, "purposes": ["bootstrap"]},
            }
            att = experiments.register_experiment(
                spec, dev, val, hold, reg, "validation", engine_path=binary, code_files=code_map
            )
            bin_sha = experiments.file_sha256(binary)

            def _stub_eval(h, t, tk, on_session=None):
                for i, v in enumerate([12_000, 15_000, 9_000, 18_000, 11_000, 16_000, 13_000, 14_000]):
                    row = {"date": f"2026-01-{i + 1:02d}", "sha256": "1" * 64, "status": "COMPLETE", "net_p": v}
                    if on_session is not None:
                        on_session(row)
                return {"mode": "SIMULATION_ONLY", "strategy_qualification": "UNQUALIFIED", "engine_sha256": bin_sha}

            experiments.execute_attempt(
                att, dev, val, hold, evaluator=_stub_eval, engine_path=binary, code_files=code_map
            )
            sessions = [
                {"date": f"2026-01-{i + 1:02d}", "flat": True, "closed": 2, "wins": 2,
                 "net_p": v, "fees_p": 400, "turnover_p": 100_000, "locked": False}
                for i, v in enumerate([12_000, 15_000, 9_000, 18_000, 11_000, 16_000, 13_000, 14_000])
            ]
            good_mat = [
                [-0.01, 0.05, 0.00],
                [-0.02, 0.06, 0.01],
                [0.00, 0.04, -0.01],
                [-0.01, 0.07, 0.00],
                [-0.01, 0.05, 0.01],
                [-0.02, 0.06, 0.00],
                [0.00, 0.04, 0.01],
                [-0.01, 0.05, -0.01],
            ]
            # Real Rust agents.exe --math-eval bridge (math_runner=None)
            res = qual.qualify_experiment(
                att,
                reg,
                sessions=sessions,
                performance_matrix=good_mat,
                num_pbo_partitions=4,
                trial_sharpes=[2.5],
                effective_independent_trials=1,
                effective_trials_assumption="single preregistered trial",
                development=dev,
                validation=val,
                holdout=hold,
                engine_path=binary,
                code_files=code_map,
                math_runner=None,
            )
            self.assertEqual(res["outcome"], qual.OUTCOME_QUALIFIED)
            self.assertEqual(res["execution_mode"], "SIMULATION_ONLY")
            self.assertFalse(res["authorizes_live_trading"])
            # Cross-check Sharpe & raw kurtosis against independent Fraction/Decimal oracle
            rets = [Fraction(s["net_p"], 5_000_000) for s in sessions]
            mu = sum(rets) / len(rets)
            var_s = sum((r - mu) ** 2 for r in rets) / (len(rets) - 1)
            m2 = sum((r - mu) ** 2 for r in rets) / len(rets)
            m4 = sum((r - mu) ** 4 for r in rets) / len(rets)
            exp_sr = float(
                (Decimal(mu.numerator) / Decimal(mu.denominator))
                / (Decimal(var_s.numerator) / Decimal(var_s.denominator)).sqrt()
            )
            exp_kurt = float(
                (Decimal(m4.numerator) / Decimal(m4.denominator))
                / ((Decimal(m2.numerator) / Decimal(m2.denominator)) ** 2)
            )
            self._assert_rel(res["metrics"]["sharpe"]["value"], exp_sr, 1e-13, "e2e_sharpe")
            self._assert_rel(res["metrics"]["raw_kurtosis"]["value"], exp_kurt, 1e-12, "e2e_raw_kurt")
            self._assert_rel(res["metrics"]["pbo"]["pbo"], 0.0, 1e-13, "e2e_pbo")


if __name__ == "__main__":
    unittest.main()
