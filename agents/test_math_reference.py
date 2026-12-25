"""Independent Python stdlib reference oracle suite for V6-16 Slice 1.

Uses ONLY Python standard library (`fractions.Fraction`, `decimal.Decimal` at
80-digit precision, `math.ulp`, `subprocess`) and invokes the compiled Rust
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
            return ~bits & 0xFFFFFFFFFFFFFFFF
        return bits ^ (1 << 63)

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
        self.assertEqual(parts5[2:6], ["0", "1", "2", "2"])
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


if __name__ == "__main__":
    unittest.main()
